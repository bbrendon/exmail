//! Mapping between [`ex_pim::CalendarItem`] and iCalendar objects, following MS-OXCICAL where it matters for
//! Outlook (`X-MICROSOFT-CDO-*`, UID <-> GlobalObjectId, `RECURRENCE-ID` exceptions, `EXDATE`).

use super::model::{Alarm, CalAddress, Calendar, DateValue, Event, Method, Trigger, ZoneResolver};
use super::lex::Property;
use super::vtimezone::vtimezone_for;
use crate::goid;
use crate::recur::{RRule, parse_rrule, rule_from_pim, rule_to_pim};
use crate::series::all_day_date;
use crate::tz::Zone;
use chrono::{DateTime, Datelike, Duration, Utc};
use ex_pim::{Attendee, AttendeeDetail, AttendeeKind, Body, BodyKind, BusyStatus, CalendarException, CalendarItem, Importance, Person, ResponseStatus, Sensitivity};
use serde_json::json;
use std::collections::BTreeMap;

/// Which names `TZID` parameters carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TzidStyle {
    /// IANA names (`Europe/Berlin`): what Google, Apple and Thunderbird write; Outlook reads them with the
    /// embedded `VTIMEZONE`.
    #[default]
    Iana,
    /// Windows names (`W. Europe Standard Time`): what Outlook and Exchange write.
    Windows,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub method: Option<Method>,
    pub prodid: Option<String>,
    pub tzid_style: TzidStyle,
    /// Used for `DTSTAMP` when the item has none.
    pub now: DateTime<Utc>,
    pub include_alarms: bool,
    /// Write the `X-MICROSOFT-CDO-*` / `X-MICROSOFT-DISALLOW-COUNTER` properties Outlook reads.
    pub outlook_extensions: bool,
    /// Write `ATTENDEE` `RSVP=TRUE`.
    pub rsvp: bool,
    /// `LANGUAGE` parameter of `SUMMARY`, `DESCRIPTION` and `LOCATION` (the mailbox language, e.g. `en-US`);
    /// `None` writes none.
    pub language: Option<String>,
    /// The export is the body of a meeting request: `X-MICROSOFT-CDO-BUSYSTATUS` is `TENTATIVE` (unless the
    /// meeting is free) and `X-MICROSOFT-CDO-INTENDEDSTATUS` carries the organizer's status.
    pub request_status: bool,
}

impl ExportOptions {
    pub fn new(now: DateTime<Utc>) -> ExportOptions {
        ExportOptions { method: None, prodid: None, tzid_style: TzidStyle::Iana, now, include_alarms: true, outlook_extensions: true, rsvp: true, language: None, request_status: false }
    }
    pub fn method(mut self, m: Method) -> ExportOptions {
        self.method = Some(m);
        self
    }
}

#[derive(Debug, Clone)]
pub struct ImportOptions {
    /// Zone for floating times and dates (the calendar owner's zone).
    pub default_zone: Zone,
    pub now: DateTime<Utc>,
}

impl ImportOptions {
    pub fn new(default_zone: Zone, now: DateTime<Utc>) -> ImportOptions {
        ImportOptions { default_zone, now }
    }
}

/// One item read from iCalendar.
#[derive(Debug, Clone, PartialEq)]
pub struct Imported {
    pub item: CalendarItem,
    pub method: Option<Method>,
    /// Set when the data describes a single occurrence (`RECURRENCE-ID`) of a series whose master was not in
    /// the data: the instant of the original occurrence. `item` then holds that occurrence's values.
    pub recurrence_id: Option<DateTime<Utc>>,
    /// `RECURRENCE-ID;RANGE=THISANDFUTURE` was used (not applied).
    pub this_and_future: bool,
    /// Things that could not be represented (unsupported `RRULE`, unknown `TZID`, ...).
    pub warnings: Vec<String>,
}

// ------------------------------------------------------------------------------------------------ export

struct Ctx<'a> {
    opts: &'a ExportOptions,
    zones: BTreeMap<String, Zone>,
}

impl Ctx<'_> {
    fn tzid_of(&mut self, z: &Zone) -> String {
        let id = match self.opts.tzid_style {
            TzidStyle::Iana => z.iana_name().map(str::to_owned).unwrap_or_else(|| z.name()),
            TzidStyle::Windows => z.windows_name().unwrap_or_else(|| z.name()),
        };
        self.zones.entry(id.clone()).or_insert_with(|| z.clone());
        id
    }

    /// The value of `t` in `zone` (`None`: UTC).
    fn value(&mut self, zone: Option<&Zone>, t: DateTime<Utc>) -> DateValue {
        match zone {
            Some(z) if !z.is_utc() => DateValue::Zoned { local: z.to_local(t), tzid: self.tzid_of(z) },
            _ => DateValue::Utc(t),
        }
    }
}

pub fn partstat_of(r: ResponseStatus) -> &'static str {
    match r {
        ResponseStatus::Accepted | ResponseStatus::Organizer => "ACCEPTED",
        ResponseStatus::Declined => "DECLINED",
        ResponseStatus::Tentative => "TENTATIVE",
        ResponseStatus::Unknown | ResponseStatus::NotResponded => "NEEDS-ACTION",
    }
}

pub fn response_of(partstat: Option<&str>) -> ResponseStatus {
    match partstat {
        Some("ACCEPTED") | Some("COMPLETED") | Some("IN-PROCESS") => ResponseStatus::Accepted,
        Some("DECLINED") => ResponseStatus::Declined,
        Some("TENTATIVE") => ResponseStatus::Tentative,
        Some("NEEDS-ACTION") | Some("DELEGATED") => ResponseStatus::NotResponded,
        _ => ResponseStatus::NotResponded,
    }
}

fn detail_of<'a>(item: &'a CalendarItem, email: &str) -> Option<&'a AttendeeDetail> {
    item.attendee_details.iter().find(|d| d.email.eq_ignore_ascii_case(email))
}

// A resource has CUTYPE=ROOM or RESOURCE and no ROLE, others ROLE=OPT-PARTICIPANT
// or REQ-PARTICIPANT; PARTSTAT is NEEDS-ACTION in everything but replies (the responses are tracked on the
// organizer's side, not sent); RSVP follows PidTagResponseRequested.
fn cal_address(item: &CalendarItem, a: &Attendee, opts: &ExportOptions) -> CalAddress {
    let d = detail_of(item, &a.email);
    let cutype = d.and_then(|d| d.cutype.clone()).or_else(|| (a.kind == AttendeeKind::Resource).then(|| "RESOURCE".to_owned()));
    let role = match a.kind {
        AttendeeKind::Required => Some("REQ-PARTICIPANT"),
        AttendeeKind::Optional => Some("OPT-PARTICIPANT"),
        AttendeeKind::Resource => None,
    };
    CalAddress {
        address: a.email.clone(),
        cn: (!a.name.is_empty()).then(|| a.name.clone()),
        role: role.map(Into::into),
        partstat: Some(if opts.method.as_ref().is_some_and(|m| matches!(m, Method::Reply | Method::Counter)) { partstat_of(a.response) } else { "NEEDS-ACTION" }.into()),
        rsvp: d.and_then(|d| d.rsvp).or_else(|| opts.rsvp.then_some(item.response_requested != Some(false))),
        cutype,
        delegated_to: d.map(|d| d.delegated_to.clone()).unwrap_or_default(),
        delegated_from: d.map(|d| d.delegated_from.clone()).unwrap_or_default(),
        sent_by: d.and_then(|d| d.sent_by.clone()),
        ..Default::default()
    }
}

pub(crate) fn busy_name(b: BusyStatus) -> &'static str {
    match b {
        BusyStatus::Free => "FREE",
        BusyStatus::Tentative => "TENTATIVE",
        BusyStatus::Busy => "BUSY",
        BusyStatus::OutOfOffice => "OOF",
        BusyStatus::WorkingElsewhere => "WORKINGELSEWHERE",
    }
}

fn busy_ical_name(b: BusyStatus) -> &'static str {
    match b {
        BusyStatus::Free | BusyStatus::WorkingElsewhere => "FREE",
        BusyStatus::Tentative => "TENTATIVE",
        BusyStatus::OutOfOffice => "OOF",
        BusyStatus::Busy => "BUSY",
    }
}

pub(crate) fn busy_from(name: &str) -> Option<BusyStatus> {
    match name.trim().to_ascii_uppercase().as_str() {
        "FREE" => Some(BusyStatus::Free),
        "TENTATIVE" => Some(BusyStatus::Tentative),
        "BUSY" => Some(BusyStatus::Busy),
        "OOF" => Some(BusyStatus::OutOfOffice),
        "WORKINGELSEWHERE" => Some(BusyStatus::WorkingElsewhere),
        _ => None,
    }
}

fn class_of(s: Sensitivity) -> Option<&'static str> {
    Some(match s {
        Sensitivity::Normal => "PUBLIC",
        Sensitivity::Personal => "PERSONAL",
        Sensitivity::Private => "PRIVATE",
        Sensitivity::Confidential => "CONFIDENTIAL",
    })
}

fn alarm_for(minutes: u32) -> Alarm {
    Alarm { action: "DISPLAY".into(), trigger: Trigger::Relative { offset: -Duration::minutes(i64::from(minutes)), from_end: false }, description: Some("REMINDER".into()), other: vec![] }
}

fn set_body(e: &mut Event, body: &Option<Body>) {
    if let Some(b) = body {
        e.description = Some(b.as_plain());
        if b.kind == BodyKind::Html {
            e.html_description = Some(b.text.clone());
        }
    }
}

struct Fields<'a> {
    subject: &'a str,
    location: &'a str,
    body: &'a Option<Body>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    all_day: bool,
    busy: BusyStatus,
    sensitivity: Sensitivity,
    reminder: Option<u32>,
    categories: &'a [String],
    attendees: &'a [Attendee],
}

/// DTSTART / DTEND of an occurrence (all-day events use dates, end exclusive).
fn set_times(e: &mut Event, ctx: &mut Ctx, item: &CalendarItem, zone: &Option<Zone>, f: &Fields) {
    let Some(start) = f.start else { return };
    let end = f.end.unwrap_or(start);
    let z = zone.clone().unwrap_or_else(Zone::utc);
    if f.all_day {
        let sd = all_day_date(&z, start);
        let mut ed = all_day_date(&z, end);
        if ed <= sd {
            ed = sd + Duration::days(1);
        }
        e.dtstart = Some(DateValue::Date(sd));
        e.dtend = Some(DateValue::Date(ed));
    } else {
        e.dtstart = Some(ctx.value(zone.as_ref(), start));
        let end_zone = if item.end_timezone.is_some() { Some(Zone::end_for_item(item)) } else { zone.clone() };
        e.dtend = Some(ctx.value(end_zone.as_ref(), end));
    }
}

fn fill_common(e: &mut Event, ctx: &mut Ctx, item: &CalendarItem, f: &Fields) {
    e.uid = goid::uid_of_item(item);
    let reply = ctx.opts.method.as_ref().is_some_and(|m| matches!(m, Method::Reply | Method::Counter));
    let critical = if reply { item.attendee_critical_change } else { item.dtstamp };
    e.dtstamp = Some(critical.or(item.last_modified).unwrap_or(ctx.opts.now));
    e.sequence = Some(item.sequence);
    if !f.subject.is_empty() {
        e.summary = Some(f.subject.to_owned());
    }
    if !f.location.is_empty() {
        e.location = Some(f.location.to_owned());
    }
    set_body(e, f.body);
    e.organizer = item.organizer.as_ref().filter(|o| !o.email.is_empty()).map(|o| CalAddress { address: o.email.clone(), cn: (!o.name.is_empty()).then(|| o.name.clone()), ..Default::default() });
    e.attendees = f.attendees.iter().filter(|a| !a.email.is_empty()).map(|a| cal_address(item, a, ctx.opts)).collect();
    e.categories = f.categories.to_vec();
    e.class = class_of(f.sensitivity).map(str::to_owned);
    e.priority = Some(match item.importance {
        Importance::High => 1,
        Importance::Low => 9,
        Importance::Normal => 5,
    });
    e.language = ctx.opts.language.clone();
    e.transp = Some(if f.busy == BusyStatus::Free { "TRANSPARENT" } else { "OPAQUE" }.into());
    let tentative = if item.is_meeting {
        item.extra.get("intended_busy").and_then(|v| v.as_str()).and_then(busy_from).map_or(f.busy == BusyStatus::Tentative && ctx.opts.request_status, |b| b == BusyStatus::Tentative)
    } else {
        f.busy == BusyStatus::Tentative
    };
    e.status = Some(if item.is_cancelled { "CANCELLED" } else if tentative { "TENTATIVE" } else { "CONFIRMED" }.into());
    if ctx.opts.include_alarms {
        e.alarms = f.reminder.map(alarm_for).into_iter().collect();
    }
}

/// The `X-MICROSOFT-*` properties in Exchange's order. `insttype`: 0 single, 1 recurring master, 2 occurrence,
/// 3 exception.
fn set_x_properties(e: &mut Event, ctx: &Ctx, item: &CalendarItem, f: &Fields, insttype: u8) {
    if !ctx.opts.outlook_extensions {
        return;
    }
    let mut x: Vec<(&str, String)> = vec![("X-MICROSOFT-CDO-APPT-SEQUENCE", item.sequence.to_string())];
    if let Some(id) = item.extra.get("owner_appt_id").and_then(|v| v.as_i64()) {
        x.push(("X-MICROSOFT-CDO-OWNERAPPTID", id.to_string()));
    }
    let (busy, intended) = if ctx.opts.request_status {
        (if f.busy == BusyStatus::Free { BusyStatus::Free } else { BusyStatus::Tentative }, f.busy)
    } else {
        let intended = item.extra.get("intended_busy").and_then(|v| v.as_str()).and_then(busy_from).unwrap_or(if f.busy == BusyStatus::Free { BusyStatus::Free } else { BusyStatus::Busy });
        (f.busy, intended)
    };
    x.push(("X-MICROSOFT-CDO-BUSYSTATUS", busy_ical_name(busy).to_owned()));
    x.push(("X-MICROSOFT-CDO-INTENDEDSTATUS", busy_ical_name(intended).to_owned()));
    x.push(("X-MICROSOFT-CDO-ALLDAYEVENT", if f.all_day { "TRUE" } else { "FALSE" }.to_owned()));
    x.push(("X-MICROSOFT-CDO-IMPORTANCE", item.importance.eas().to_string()));
    x.push(("X-MICROSOFT-CDO-INSTTYPE", insttype.to_string()));
    x.push(("X-MICROSOFT-DONOTFORWARDMEETING", if item.extra.get("do_not_forward").and_then(|v| v.as_bool()).unwrap_or(false) { "TRUE" } else { "FALSE" }.to_owned()));
    x.push(("X-MICROSOFT-DISALLOW-COUNTER", if item.allow_new_time_proposal == Some(false) { "TRUE" } else { "FALSE" }.to_owned()));
    let mut other = std::mem::take(&mut e.other);
    other.retain(|p| !x.iter().any(|(n, _)| p.name.eq_ignore_ascii_case(n)));
    e.other = x.into_iter().map(|(n, v)| Property::new(n, v)).chain(other).collect();
}

fn master_event(item: &CalendarItem, ctx: &mut Ctx) -> Event {
    let zone = Zone::try_for_item(item);
    let mut e = Event::default();
    let f = Fields { subject: &item.subject, location: &item.location, body: &item.body, start: item.start, end: item.end, all_day: item.all_day, busy: item.busy, sensitivity: item.sensitivity, reminder: item.reminder_minutes, categories: &item.categories, attendees: &item.attendees };
    fill_common(&mut e, ctx, item, &f);
    set_times(&mut e, ctx, item, &zone, &f);
    set_x_properties(&mut e, ctx, item, &f, if item.recurrence.is_some() { 1 } else { 0 });
    let zz = zone.clone().unwrap_or_else(Zone::utc);
    if let Some(rec) = &item.recurrence {
        // Exchange writes the pattern as it stores it: BYMONTHDAY=31 (its "31st" falls on the last day of shorter
        // months, which is how it reads the value back); it does not translate that to BYMONTHDAY=-1.
        let rule = rule_from_pim(rec);
        let start_local = item.start.map(|s| zz.to_local(s));
        e.rrules.push(rule.to_text_at(start_local, item.all_day, |l| zz.local_to_utc(l)));
        for d in &item.deleted_occurrences {
            let v = if item.all_day { DateValue::Date(all_day_date(&zz, *d)) } else { ctx.value(zone.as_ref(), *d) };
            e.exdates.push(v);
        }
    }
    e
}

fn exception_event(item: &CalendarItem, x: &CalendarException, ctx: &mut Ctx) -> Event {
    let zone = Zone::try_for_item(item);
    let zz = zone.clone().unwrap_or_else(Zone::utc);
    let attendees: &[Attendee] = if x.attendees.is_empty() { &item.attendees } else { &x.attendees };
    let subject = if x.subject.is_empty() { &item.subject } else { &x.subject };
    let location = if x.location.is_empty() && !item.location.is_empty() && x.extra.is_empty() { &item.location } else { &x.location };
    let body = if x.body.is_some() { &x.body } else { &item.body };
    let cats: &[String] = if x.categories.is_empty() { &item.categories } else { &x.categories };
    let f = Fields { subject, location, body, start: x.start.or(x.original_start), end: x.end, all_day: x.all_day, busy: x.busy, sensitivity: x.sensitivity, reminder: x.reminder_minutes, categories: cats, attendees };
    let mut e = Event::default();
    fill_common(&mut e, ctx, item, &f);
    set_times(&mut e, ctx, item, &zone, &f);
    if let Some(o) = x.original_start {
        e.recurrence_id = Some(if item.all_day { DateValue::Date(all_day_date(&zz, o)) } else { ctx.value(zone.as_ref(), o) });
    }
    set_x_properties(&mut e, ctx, item, &f, 3);
    e
}

/// The `RECURRENCE-ID` event for one occurrence of a recurring item: the exception when there is one, else the
/// plain occurrence. Used for per-occurrence iTIP messages.
pub fn occurrence_event(item: &CalendarItem, original_start: DateTime<Utc>, opts: &ExportOptions) -> Option<(Event, Vec<super::Component>)> {
    let series = crate::series::Series::from_item(item).ok()?;
    let occ = series.occurrence_at(original_start)?;
    let mut ctx = Ctx { opts, zones: BTreeMap::new() };
    let x = match occ.exception.and_then(|i| item.exceptions.get(i)) {
        Some(x) => x.clone(),
        None => CalendarException {
            original_start: Some(occ.original_start),
            start: Some(occ.start),
            end: Some(occ.end),
            all_day: occ.all_day,
            subject: item.subject.clone(),
            location: item.location.clone(),
            body: item.body.clone(),
            busy: item.busy,
            sensitivity: item.sensitivity,
            reminder_minutes: item.reminder_minutes,
            categories: item.categories.clone(),
            attendees: item.attendees.clone(),
            ..Default::default()
        },
    };
    let ev = exception_event(item, &x, &mut ctx);
    let tz = timezone_components(&ctx, item);
    Some((ev, tz))
}

fn timezone_components(ctx: &Ctx, item: &CalendarItem) -> Vec<super::Component> {
    let y0 = item.start.map_or(2026, |s| s.year());
    let y1 = item.exceptions.iter().filter_map(|e| e.start).map(|s| s.year()).max().unwrap_or(y0).max(y0 + 1);
    ctx.zones.iter().map(|(id, z)| vtimezone_for(z, id, y0 - 1, y1)).collect()
}

/// The master `VEVENT` of an item (no exceptions) and the `VTIMEZONE`s it needs.
pub fn master_event_with_zones(item: &CalendarItem, opts: &ExportOptions) -> (Event, Vec<super::Component>) {
    let mut ctx = Ctx { opts, zones: BTreeMap::new() };
    let e = master_event(item, &mut ctx);
    let tz = timezone_components(&ctx, item);
    (e, tz)
}

/// A `VCALENDAR` for one item: the master event, one `RECURRENCE-ID` event per exception, and the `VTIMEZONE`s
/// they use.
pub fn calendar_from_item(item: &CalendarItem, opts: &ExportOptions) -> Calendar {
    let mut ctx = Ctx { opts, zones: BTreeMap::new() };
    let mut events = vec![master_event(item, &mut ctx)];
    for x in &item.exceptions {
        events.push(exception_event(item, x, &mut ctx));
    }
    Calendar { prodid: opts.prodid.clone().unwrap_or_default(), method: opts.method.clone(), events, timezones: timezone_components(&ctx, item), other: vec![] }
}

/// Adds the VTIMEZONE needed by `events` built outside of [`calendar_from_item`].
pub fn timezones_for(item: &CalendarItem, opts: &ExportOptions) -> Vec<super::Component> {
    let mut ctx = Ctx { opts, zones: BTreeMap::new() };
    if let Some(z) = Zone::try_for_item(item).filter(|z| !z.is_utc()) {
        ctx.tzid_of(&z);
    }
    timezone_components(&ctx, item)
}

// ------------------------------------------------------------------------------------------------ import

fn storage_zone_id(z: &Zone) -> String {
    z.windows_name().or_else(|| z.iana_name().map(str::to_owned)).unwrap_or_else(|| z.name())
}

struct Reader<'a> {
    zones: &'a ZoneResolver,
    default: &'a Zone,
    warnings: Vec<String>,
}

impl Reader<'_> {
    fn zone_of(&mut self, v: &DateValue) -> Option<Zone> {
        match v {
            DateValue::Utc(_) => Some(Zone::utc()),
            DateValue::Zoned { tzid, .. } => match self.zones.resolve(tzid) {
                Some(z) => Some(z),
                None => {
                    self.warnings.push(format!("unknown time zone `{tzid}`, read as {}", self.default.name()));
                    Some(self.default.clone())
                }
            },
            _ => None,
        }
    }
    fn instant(&mut self, v: &DateValue, zone: &Zone) -> Option<DateTime<Utc>> {
        match v {
            DateValue::Zoned { local, tzid } => Some(self.zones.resolve(tzid).unwrap_or_else(|| zone.clone()).local_to_utc(*local)),
            other => self.zones.to_utc_lenient(other, zone),
        }
    }
}

fn attendees_of(e: &Event) -> (Vec<Attendee>, Vec<AttendeeDetail>) {
    let mut out = vec![];
    let mut details = vec![];
    for a in &e.attendees {
        if a.address.is_empty() {
            continue;
        }
        let kind = if a.is_resource() {
            AttendeeKind::Resource
        } else {
            match a.role.as_deref() {
                Some("OPT-PARTICIPANT") | Some("NON-PARTICIPANT") => AttendeeKind::Optional,
                _ => AttendeeKind::Required,
            }
        };
        let name = a.cn.clone().unwrap_or_default();
        out.push(Attendee { name, email: a.address.clone(), kind, response: response_of(a.partstat.as_deref()) });
        let notable_cutype = a.cutype.as_deref().filter(|c| *c != "INDIVIDUAL" && !c.is_empty());
        if notable_cutype.is_some() || a.rsvp.is_some() || !a.delegated_to.is_empty() || !a.delegated_from.is_empty() || a.sent_by.is_some() {
            details.push(AttendeeDetail { email: a.address.clone(), cutype: notable_cutype.map(str::to_owned), rsvp: a.rsvp, delegated_to: a.delegated_to.clone(), delegated_from: a.delegated_from.clone(), sent_by: a.sent_by.clone(), ..Default::default() });
        }
    }
    (out, details)
}

fn busy_ical(v: &str) -> Option<BusyStatus> {
    match v.to_ascii_uppercase().as_str() {
        "FREE" => Some(BusyStatus::Free),
        "TENTATIVE" => Some(BusyStatus::Tentative),
        "OOF" => Some(BusyStatus::OutOfOffice),
        _ => None,
    }
}

// PromoteTransp (TRANSPARENT = Free, OPAQUE = Busy) which wins over PromoteStatus (FREE/TENTATIVE/OOF). `None`:
// not decided by the data; VEvent.Promote then uses Free for an all-day (DATE) event, Tentative otherwise, and
// Tentative for a REQUEST.
fn busy_of(e: &Event) -> Option<BusyStatus> {
    if let Some(b) = e.x("X-MICROSOFT-CDO-BUSYSTATUS").and_then(busy_ical) {
        return Some(b);
    }
    match e.transp.as_deref().map(str::to_ascii_uppercase).as_deref() {
        Some("TRANSPARENT") => return Some(BusyStatus::Free),
        Some("OPAQUE") => return Some(BusyStatus::Busy),
        _ => {}
    }
    e.status.as_deref().and_then(busy_ical)
}

// VItemBase.PromotePriority (1-4 high, 6-9 low, else normal); neither present is normal.
fn boolean_from_string(v: &str) -> Option<bool> {
    if v.eq_ignore_ascii_case("TRUE") {
        Some(true)
    } else if v.eq_ignore_ascii_case("FALSE") {
        Some(false)
    } else {
        None
    }
}

fn importance_of(e: &Event) -> Importance {
    if let Some(v) = e.x("X-MICROSOFT-CDO-IMPORTANCE") {
        return v.trim().parse::<i64>().map_or(Importance::Normal, Importance::from_eas);
    }
    match e.priority {
        Some(1..=4) => Importance::High,
        Some(6..=9) => Importance::Low,
        _ => Importance::Normal,
    }
}

fn sensitivity_of(e: &Event) -> Sensitivity {
    match e.class.as_deref() {
        Some(c) if c.eq_ignore_ascii_case("PRIVATE") => Sensitivity::Private,
        Some(c) if c.eq_ignore_ascii_case("CONFIDENTIAL") => Sensitivity::Confidential,
        Some(c) if c.eq_ignore_ascii_case("PERSONAL") => Sensitivity::Personal,
        _ => Sensitivity::Normal,
    }
}

// VAlarm.CalculateReminderMinutesBeforeStart and Reminder.NormalizeMinutesBeforeStart (outside 0..=2629800: 15).
fn reminder_of(e: &Event, method: Option<&Method>, start: Option<DateTime<Utc>>, end: Option<DateTime<Utc>>) -> Option<u32> {
    if !matches!(method, None | Some(Method::Request | Method::Publish)) {
        return None;
    }
    let a = e.alarms.iter().find(|a| matches!(a.action.as_str(), "DISPLAY" | "AUDIO"))?;
    a.description.as_ref()?;
    let minutes = match &a.trigger {
        Trigger::Relative { offset, from_end: false } => (-*offset).num_minutes(),
        Trigger::Relative { offset, from_end: true } => (start? - (end? + Duration::minutes(offset.num_minutes()))).num_minutes(),
        Trigger::Absolute(t) => (start? - *t).num_minutes(),
    };
    Some(u32::try_from(minutes).ok().filter(|m| *m <= 2_629_800).unwrap_or(15))
}

fn body_of(e: &Event) -> Option<Body> {
    if let Some(h) = e.html_description.as_ref().filter(|h| !h.trim().is_empty()) {
        return Some(Body::html(h.clone()));
    }
    e.description.as_ref().filter(|d| !d.is_empty()).map(|d| Body::text(d.clone()))
}

/// Builds the item for one event. `master_zone` is the series zone when reading an override.
fn read_event(e: &Event, rd: &mut Reader, method: Option<&Method>) -> CalendarItem {
    let mut c = CalendarItem::default();
    goid::set_ids_from_uid(&mut c, &e.uid);
    c.subject = e.summary.clone().unwrap_or_default();
    c.location = e.location.clone().unwrap_or_default();
    c.body = body_of(e);
    c.sequence = e.sequence.unwrap_or(0);
    c.dtstamp = e.dtstamp.or(e.last_modified).or(e.created);
    if matches!(method, Some(Method::Reply | Method::Counter)) {
        c.attendee_critical_change = e.dtstamp;
    }
    c.importance = importance_of(e);
    c.categories = e.categories.clone();
    let mut busy = busy_of(e);
    if busy.is_none() && matches!(e.dtstart, Some(DateValue::Date(_))) && e.dtend.is_none() && e.duration.is_none() {
        busy = Some(BusyStatus::Free);
    }
    // A REQUEST without X-MICROSOFT-CDO-INTENDEDSTATUS keeps the data's status as the
    // intended one (Busy when undecided) and is itself Tentative; any other undecided status is Tentative.
    if method == Some(&Method::Request) {
        if e.x("X-MICROSOFT-CDO-INTENDEDSTATUS").is_none() {
            c.extra.insert("intended_busy".into(), json!(busy_name(busy.unwrap_or(BusyStatus::Busy))));
        }
        busy = Some(BusyStatus::Tentative);
    }
    c.busy = busy.unwrap_or(BusyStatus::Tentative);
    c.sensitivity = sensitivity_of(e);
    c.is_cancelled = e.status.as_deref() == Some("CANCELLED") || method == Some(&Method::Cancel);
    // Time zone and times.
    let zone = e.dtstart.as_ref().and_then(|v| rd.zone_of(v)).unwrap_or_else(|| rd.default.clone());
    let cdo_all_day = e.x("X-MICROSOFT-CDO-ALLDAYEVENT").is_some_and(|v| v.eq_ignore_ascii_case("TRUE"));
    let midnight = |v: &DateValue| match v {
        DateValue::Floating(l) | DateValue::Zoned { local: l, .. } => l.time() == chrono::NaiveTime::MIN,
        _ => false,
    };
    let all_day = match &e.dtstart {
        Some(DateValue::Date(_)) => true,
        Some(v) => cdo_all_day && midnight(v),
        None => false,
    };
    c.all_day = all_day;
    if let Some(s) = &e.dtstart {
        c.start = rd.instant(s, &zone);
    }
    c.end = match (&e.dtend, e.duration) {
        (Some(v), _) => {
            let ez = rd.zone_of(v).unwrap_or_else(|| zone.clone());
            if !matches!(v, DateValue::Date(_)) && ez != zone && !(ez.is_utc() && zone.is_utc()) && !all_day {
                c.end_timezone = Some(storage_zone_id(&ez));
            }
            rd.instant(v, &ez)
        }
        (None, Some(d)) => c.start.map(|s| s + d),
        (None, None) if all_day => e.dtstart.as_ref().and_then(|v| match v {
            DateValue::Date(d) => zone.local_to_utc(d.and_hms_opt(0, 0, 0)? + Duration::days(1)).into(),
            other => rd.instant(other, &zone).map(|s| s + Duration::days(1)),
        }),
        (None, None) => c.start,
    };
    if all_day && c.end.is_some_and(|en| c.start.is_some_and(|s| en <= s)) {
        c.end = c.start.map(|s| zone.local_to_utc(zone.to_local(s) + Duration::days(1)));
    }
    // Item zone.
    if e.dtstart.is_some() {
        c.timezone = Some(if zone.is_utc() { "UTC".to_owned() } else { storage_zone_id(&zone) });
        if let Some(r) = zone.rules() {
            c.time_zone_rules = Some(r.clone());
        }
    }
    // People.
    c.organizer = e.organizer.as_ref().map(|o| Person { name: o.cn.clone().unwrap_or_default(), email: o.address.clone() });
    let (att, details) = attendees_of(e);
    c.is_meeting = !att.is_empty();
    c.attendees = att;
    c.attendee_details = details;
    // An answer is asked when an attendee that is no resource has it asked
    // (CalendarAttendee.IsResponseRequested: true unless RSVP says FALSE); a request for resources only asks when one of
    // them has it (ResponseRequestedForResourceOnlyMeetings); a request without attendees asks none.
    let request = matches!(method, Some(Method::Request));
    let asked = |resource: bool| e.attendees.iter().filter(|a| a.is_resource() == resource).map(|a| a.rsvp != Some(false)).reduce(|a, b| a || b);
    let requested = asked(false).or_else(|| if request { asked(true) } else { None }).unwrap_or(false);
    if request || !e.attendees.is_empty() {
        c.response_requested = Some(requested);
    }
    c.reminder_minutes = reminder_of(e, method, c.start, c.end);
    if let Some(b) = e.x("X-MICROSOFT-DISALLOW-COUNTER").and_then(boolean_from_string) {
        c.allow_new_time_proposal = Some(!b);
    }
    if let Some(b) = e.x("X-MICROSOFT-DONOTFORWARDMEETING").and_then(boolean_from_string) {
        c.extra.insert("do_not_forward".into(), json!(b));
    }
    if let Some(id) = e.x("X-MICROSOFT-CDO-OWNERAPPTID").and_then(|v| v.trim().parse::<i64>().ok()) {
        c.extra.insert("owner_appt_id".into(), json!(id));
    }
    // OOF is Busy.
    if let Some(v) = e.x("X-MICROSOFT-CDO-INTENDEDSTATUS") {
        c.extra.insert("intended_busy".into(), json!(busy_name(busy_ical(v).unwrap_or(BusyStatus::Busy))));
    }
    if !e.comments.is_empty() {
        c.extra.insert("ical_comment".into(), json!(e.comments.join("\n")));
    }
    // Recurrence.
    if let Some(raw) = e.rrules.first() {
        match parse_rrule(raw).and_then(|r: RRule| {
            let start_local = c.start.map(|s| zone.to_local(s)).unwrap_or_default();
            rule_to_pim(&r, start_local, &zone)
        }) {
            Ok(r) => c.recurrence = Some(r),
            Err(err) => {
                rd.warnings.push(format!("RRULE `{raw}` not applied: {err}"));
                c.extra.insert("ical_rrule".into(), json!(raw));
            }
        }
        if !e.rdates.is_empty() {
            rd.warnings.push("RDATE is not supported and was ignored".into());
        }
        for d in &e.exdates {
            let inst = match d {
                DateValue::Date(date) => zone.local_to_utc(date.and_hms_opt(0, 0, 0).unwrap_or_default()),
                other => match rd.instant(other, &zone) {
                    Some(t) => t,
                    None => continue,
                },
            };
            c.deleted_occurrences.push(inst);
        }
    }
    c
}

pub(crate) fn exception_of(master: &CalendarItem, o: &CalendarItem, original: DateTime<Utc>) -> CalendarException {
    CalendarException {
        original_start: Some(original),
        start: o.start,
        end: o.end,
        all_day: o.all_day,
        subject: o.subject.clone(),
        location: o.location.clone(),
        body: o.body.clone(),
        busy: o.busy,
        sensitivity: o.sensitivity,
        reminder_minutes: o.reminder_minutes,
        categories: o.categories.clone(),
        attendees: if o.attendees == master.attendees { vec![] } else { o.attendees.clone() },
        attachments: if o.attachments == master.attachments { vec![] } else { o.attachments.clone() },
        reply_time: None,
        created: None,
        modified: None,
        extra: Default::default(),
    }
}

/// Reads the items of a calendar: events with the same `UID` form one item (master plus `RECURRENCE-ID`
/// overrides as exceptions; an override whose `STATUS` is `CANCELLED` becomes a deleted occurrence). Overrides
/// without a master in the data are returned separately with [`Imported::recurrence_id`] set.
pub fn items_from_calendar(cal: &Calendar, opts: &ImportOptions) -> Vec<Imported> {
    let zones = cal.zones();
    let mut order: Vec<String> = vec![];
    let mut groups: BTreeMap<String, Vec<&Event>> = BTreeMap::new();
    for e in &cal.events {
        let key = e.uid.clone();
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(e);
    }
    let mut out = vec![];
    for uid in order {
        let evs = &groups[&uid];
        let master = evs.iter().find(|e| e.recurrence_id.is_none());
        let overrides: Vec<&&Event> = evs.iter().filter(|e| e.recurrence_id.is_some()).collect();
        let mut rd = Reader { zones: &zones, default: &opts.default_zone, warnings: vec![] };
        if let Some(m) = master {
            let mut item = read_event(m, &mut rd, cal.method.as_ref());
            let zone = Zone::for_item(&item);
            for o in overrides {
                let Some(rid) = &o.recurrence_id else { continue };
                let original = match rid {
                    DateValue::Date(d) => zone.local_to_utc(d.and_hms_opt(0, 0, 0).unwrap_or_default()),
                    other => rd.instant(other, &zone).unwrap_or_default(),
                };
                if o.status.as_deref() == Some("CANCELLED") {
                    item.deleted_occurrences.push(original);
                    continue;
                }
                let oi = read_event(o, &mut rd, cal.method.as_ref());
                item.exceptions.push(exception_of(&item, &oi, original));
            }
            out.push(Imported { item, method: cal.method.clone(), recurrence_id: None, this_and_future: false, warnings: rd.warnings });
        } else {
            for o in overrides {
                let Some(rid) = &o.recurrence_id else { continue };
                let item = read_event(o, &mut rd, cal.method.as_ref());
                let zone = Zone::try_for_item(&item).unwrap_or_else(|| opts.default_zone.clone());
                let original = match rid {
                    DateValue::Date(d) => zone.local_to_utc(d.and_hms_opt(0, 0, 0).unwrap_or_default()),
                    other => rd.instant(other, &zone).unwrap_or_default(),
                };
                out.push(Imported { item, method: cal.method.clone(), recurrence_id: Some(original), this_and_future: o.recurrence_range_future, warnings: std::mem::take(&mut rd.warnings) });
            }
        }
    }
    out
}

/// Why Exchange refuses a calendar for import, `None` when it accepts it.
// No METHOD is PUBLISH.
pub fn import_rejection(cal: &Calendar) -> Option<String> {
    match &cal.method {
        None | Some(Method::Publish | Method::Request | Method::Cancel | Method::Refresh | Method::Reply | Method::Counter) => {}
        Some(_) => return Some("METHOD".to_owned()),
    }
    let publish = matches!(cal.method, None | Some(Method::Publish));
    if !publish && cal.events.is_empty() {
        return Some("VEVENT".to_owned());
    }
    if publish && cal.events.len() > 10_000 {
        return Some("Calendar over the limit of VEvents. Skipping.".to_owned());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(extra: &str, method: &str) -> Calendar {
        let m = if method.is_empty() { String::new() } else { format!("METHOD:{method}\r\n") };
        Calendar::parse(&format!("BEGIN:VCALENDAR\r\nPRODID:-//x//y//EN\r\nVERSION:2.0\r\n{m}BEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20261204T090000Z\r\nDTEND:20261204T100000Z\r\n{extra}END:VEVENT\r\nEND:VCALENDAR\r\n")).unwrap()
    }
    fn item(extra: &str, method: &str) -> CalendarItem {
        let cal = parse(extra, method);
        items_from_calendar(&cal, &ImportOptions::new(Zone::utc(), Utc::now())).remove(0).item
    }
    const ALARM: &str = "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT30M\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\n";

    #[test]
    fn class_personal_is_read() {
        assert_eq!(item("CLASS:personal\r\n", "PUBLISH").sensitivity, Sensitivity::Personal);
        assert_eq!(item("CLASS:CONFIDENTIAL\r\n", "").sensitivity, Sensitivity::Confidential);
    }

    #[test]
    fn busy_status_precedence_and_defaults() {
        assert_eq!(item("", "PUBLISH").busy, BusyStatus::Tentative);
        assert_eq!(item("TRANSP:OPAQUE\r\n", "PUBLISH").busy, BusyStatus::Busy);
        assert_eq!(item("TRANSP:TRANSPARENT\r\nX-MICROSOFT-CDO-BUSYSTATUS:BUSY\r\n", "PUBLISH").busy, BusyStatus::Free);
        assert_eq!(item("TRANSP:OPAQUE\r\nX-MICROSOFT-CDO-BUSYSTATUS:OOF\r\n", "PUBLISH").busy, BusyStatus::OutOfOffice);
        assert_eq!(item("X-MICROSOFT-CDO-BUSYSTATUS:WORKINGELSEWHERE\r\n", "PUBLISH").busy, BusyStatus::Tentative);
        let r = item("TRANSP:OPAQUE\r\nX-MICROSOFT-CDO-INTENDEDSTATUS:whatever\r\n", "REQUEST");
        assert_eq!(r.busy, BusyStatus::Tentative);
        assert_eq!(r.extra.get("intended_busy").and_then(|v| v.as_str()), Some("BUSY"));
        let all_day = Calendar::parse("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART;VALUE=DATE:20261204\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n").unwrap();
        let got = items_from_calendar(&all_day, &ImportOptions::new(Zone::utc(), Utc::now())).remove(0).item;
        assert_eq!(got.busy, BusyStatus::Free);
    }

    #[test]
    fn working_elsewhere_is_written_as_free() {
        assert_eq!(busy_ical_name(BusyStatus::WorkingElsewhere), "FREE");
    }

    #[test]
    fn reminder_rules() {
        assert_eq!(item(ALARM, "REQUEST").reminder_minutes, Some(30));
        assert_eq!(item(ALARM, "").reminder_minutes, Some(30));
        // Only REQUEST and PUBLISH carry reminders.
        assert_eq!(item(ALARM, "CANCEL").reminder_minutes, None);
        assert_eq!(item(ALARM, "REPLY").reminder_minutes, None);
        // Email alarms are not the reminder; the first display alarm is.
        let email = "BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT5M\r\nDESCRIPTION:x\r\nEND:VALARM\r\n";
        assert_eq!(item(email, "PUBLISH").reminder_minutes, None);
        assert_eq!(item(&format!("{email}{ALARM}"), "PUBLISH").reminder_minutes, Some(30));
        // No DESCRIPTION or no ACTION: the alarm does not validate.
        assert_eq!(item("BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT30M\r\nEND:VALARM\r\n", "PUBLISH").reminder_minutes, None);
        assert_eq!(item("BEGIN:VALARM\r\nTRIGGER:-PT30M\r\nDESCRIPTION:x\r\nEND:VALARM\r\n", "PUBLISH").reminder_minutes, None);
        // Out of range (after the start) is the default 15; AUDIO counts as display; RELATED=END is relative to the end.
        assert_eq!(item("BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:PT10M\r\nDESCRIPTION:x\r\nEND:VALARM\r\n", "PUBLISH").reminder_minutes, Some(15));
        assert_eq!(item("BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT1H\r\nDESCRIPTION:x\r\nEND:VALARM\r\n", "PUBLISH").reminder_minutes, Some(60));
        assert_eq!(item("BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;RELATED=END:-PT10M\r\nDESCRIPTION:x\r\nEND:VALARM\r\n", "PUBLISH").reminder_minutes, Some(15)); // start - (end + offset) = -50, out of range
    }

    #[test]
    fn unsupported_methods_are_rejected() {
        assert_eq!(import_rejection(&parse("", "REQUEST")), None);
        assert_eq!(import_rejection(&parse("", "")), None);
        assert_eq!(import_rejection(&parse("", "ADD")).as_deref(), Some("METHOD"));
        assert_eq!(import_rejection(&parse("", "DECLINECOUNTER")).as_deref(), Some("METHOD"));
        assert_eq!(import_rejection(&parse("", "BOGUS")).as_deref(), Some("METHOD"));
        let empty = Calendar::parse("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n").unwrap();
        assert_eq!(import_rejection(&empty).as_deref(), Some("VEVENT"));
    }
}
