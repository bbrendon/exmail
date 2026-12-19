//! GetUserAvailability: free/busy of mailboxes, rooms and distribution lists.
//!

use super::error_message;
use crate::{
    Ctx, Ver,
    error::{EwsError, R},
    props,
    xml::{NS_M, NS_T, Node, Out},
};
use chrono::{DateTime, NaiveDateTime, Utc};
use ex_cal::Zone;
use ex_directory::Recipient;
use ex_pim::{BusyStatus, CalendarItem, ResponseStatus, Sensitivity, Weekday, ZoneRules, ZoneTransition};
use ex_store::{AccountKind, Folder, FolderRole, folder_rights as fr};

/// `Configuration`: MaximumQueryIntervalDays, MaximumIdentityArraySize, MaximumResultSetSize,
/// MaximumGroupMemberCount.
const MAX_DAYS: i64 = 62;
const MAX_MAILBOXES: usize = 100;
const MAX_EVENTS: usize = 1000;
const MAX_GROUP_MEMBERS: usize = 20;

// `FreeBusyViewType` flags.
const MERGED: u32 = 1;
const FREE_BUSY: u32 = 0x20;
const DETAILED: u32 = 0x60;

fn view_flags(s: &str) -> Option<u32> {
    Some(match s {
        "None" => 0,
        "MergedOnly" => MERGED,
        "FreeBusy" => FREE_BUSY,
        "FreeBusyMerged" => FREE_BUSY | MERGED,
        "Detailed" => DETAILED,
        "DetailedMerged" => DETAILED | MERGED,
        _ => return None,
    })
}

fn view_name(v: u32) -> &'static str {
    match v {
        MERGED => "MergedOnly",
        FREE_BUSY => "FreeBusy",
        x if x == FREE_BUSY | MERGED => "FreeBusyMerged",
        DETAILED => "Detailed",
        x if x == DETAILED | MERGED => "DetailedMerged",
        _ => "None",
    }
}

/// `FreeBusyPermissionLevel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    None,
    Simple,
    Detail,
    Owner,
}

/// `CalendarQuery.GetReturnView`: the requested view, cut down to what the permission allows.
fn return_view(requested: u32, level: Level) -> u32 {
    let allowed = match level {
        Level::None => 0,
        Level::Simple => FREE_BUSY,
        Level::Detail | Level::Owner => DETAILED,
    };
    let (want, have) = if requested & MERGED != 0 { (requested | MERGED, allowed | MERGED) } else { (requested, allowed) };
    want.min(have)
}

/// An availability failure: the `ErrorConstants` value, the response code, and `Strings` text.
fn failure(code: &'static str, ex_type: &str, ex_code: u32, text: String) -> EwsError {
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".into());
    let ns = crate::xml::NS_E;
    let mut x = Out::new();
    x.el_attrs("ExceptionType", &[("xmlns", ns)], ex_type);
    x.el_attrs("ExceptionCode", &[("xmlns", ns)], &ex_code.to_string());
    x.el_attrs("ExceptionServerName", &[("xmlns", ns)], &host);
    x.el_attrs("ExceptionMessage", &[("xmlns", ns)], &text);
    let xml = x.finish();
    EwsError { code, message: text, message_xml: Some(xml) }
}

/// A failure of one mailbox of the request (`AvailabilityException`): the message is `ToString()` of the exception (type
/// name, text, new line, server name and location identifier); `MessageXml` has the text with the LID.
fn failure_at(ctx: &Ctx, code: &'static str, ex_type: &str, ex_code: u32, text: String, lid: u32) -> EwsError {
    let host = ctx.state.config.hostname.split('.').next().unwrap_or("localhost").to_ascii_uppercase();
    let ns = crate::xml::NS_E;
    let mut x = Out::new();
    x.el_attrs("ExceptionType", &[("xmlns", ns)], ex_type);
    x.el_attrs("ExceptionCode", &[("xmlns", ns)], &ex_code.to_string());
    x.el_attrs("ExceptionServerName", &[("xmlns", ns)], &host);
    x.el_attrs("ExceptionMessage", &[("xmlns", ns)], &format!("{text} LID: {lid}"));
    let message = format!("Microsoft.Exchange.InfoWorker.Common.Availability.{ex_type}: {text}\r\n. Name of the server where exception originated: {host}. LID: {lid}");
    EwsError { code, message, message_xml: Some(x.finish()) }
}

fn mailbox_not_found(ctx: &Ctx, address: &str) -> EwsError {
    failure_at(ctx, "ErrorMailRecipientNotFound", "MailRecipientNotFoundException", 5009, format!("Unable to resolve e-mail address {address} to an Active Directory object."), 43324)
}
fn no_access(ctx: &Ctx) -> EwsError {
    failure_at(ctx, "ErrorNoFreeBusyAccess", "NoFreeBusyAccessException", 5037, "The caller does not have access to free/busy data.".into(), 40764)
}

// ------------------------------------------------------------------ the request

struct Request {
    zone: Zone,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    interval: i64,
    view: u32,
    default_only: bool,
    new_ver: bool,
}

/// `SerializableTimeZone` (`Bias`, `StandardTime`, `DaylightTime`) as a zone.
fn zone_of(tz: &Node) -> R<Zone> {
    let int = |n: &Node, name: &str| n.t_text(name).and_then(|v| v.trim().parse::<i32>().ok());
    let bias = int(tz, "Bias").ok_or_else(|| EwsError::msg("ErrorInvalidTimeZone", "The time zone bias is invalid. Allowable range is between -1000 and 1000."))?;
    let part = |n: Option<&Node>| -> Option<(i32, ZoneTransition)> {
        let n = n?;
        let month = int(n, "Month")? as u8;
        if month == 0 {
            return None;
        }
        let time = n.t_text("Time").unwrap_or("00:00:00");
        let mut it = time.split(':').map(|x| x.trim().parse::<u8>().unwrap_or(0));
        let (hour, minute) = (it.next().unwrap_or(0), it.next().unwrap_or(0));
        let weekday = n.t_text("DayOfWeek").and_then(Weekday::parse).unwrap_or(Weekday::Sunday);
        Some((int(n, "Bias").unwrap_or(0), ZoneTransition { month, week: int(n, "DayOrder").unwrap_or(1).clamp(1, 5) as u8, weekday, hour, minute, second: 0, year: None, day: None }))
    };
    let std = part(tz.t("StandardTime"));
    let dst = part(tz.t("DaylightTime"));
    let rule = ex_pim::ZoneRule {
        from_year: 0,
        bias,
        standard_bias: std.as_ref().map_or(0, |s| s.0),
        daylight_bias: dst.as_ref().map_or(0, |s| s.0),
        standard_start: if dst.is_some() { std.map(|s| s.1) } else { None },
        daylight_start: if std.is_some() { dst.map(|s| s.1) } else { None },
    };
    Ok(Zone::from_rules(&ZoneRules { name: "Request time zone".into(), standard_name: "Standard".into(), daylight_name: "Daylight".into(), rules: vec![rule] }))
}

/// A wall-clock time in the request zone, or an absolute one when it carries an offset.
fn parse_time(zone: &Zone, s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if s.ends_with('Z') || s.get(10..).unwrap_or("").contains(['+', '-']) {
        return props::parse_dt(s);
    }
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| zone.local_to_utc(n))
}

fn parse_request(ctx: &Ctx, req: &Node) -> R<Request> {
    let zone = match req.t("TimeZone") {
        Some(tz) => zone_of(tz)?,
        None => Zone::utc(),
    };
    let opts = req.t("FreeBusyViewOptions").ok_or_else(|| EwsError::msg("ErrorMissingArgument", "You must specify FreeBusyViewOptions."))?;
    let view = match opts.t_text("RequestedView") {
        Some(v) => view_flags(v.trim()).ok_or_else(|| EwsError::msg("ErrorInvalidFreeBusyViewType", "The free/busy view type specified in the request is invalid."))?,
        None => FREE_BUSY,
    };
    if view == 0 {
        return Err(EwsError::msg("ErrorInvalidFreeBusyViewType", "The free/busy view type specified in the request is invalid."));
    }
    let interval = opts.t_text("MergedFreeBusyIntervalInMinutes").and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(30);
    let tw = opts.t("TimeWindow").ok_or_else(|| EwsError::msg("ErrorMissingArgument", "You must specify FreeBusyViewOptions.TimeWindow."))?;
    let bad = || EwsError::msg("ErrorInvalidTimeInterval", "The time duration specified for FreeBusyViewOptions.TimeWindow is invalid.");
    let start = tw.t_text("StartTime").and_then(|s| parse_time(&zone, s)).ok_or_else(bad)?;
    let end = tw.t_text("EndTime").and_then(|s| parse_time(&zone, s)).ok_or_else(bad)?;
    if end <= start {
        return Err(bad());
    }
    if !(5..=1440).contains(&interval) {
        return Err(EwsError::msg("ErrorInvalidMergedFreeBusyInterval", "The specified merged free/busy interval is not valid. Specify an interval that is less than the free/busy time window and  between 5 and 1440 minutes."));
    }
    let days = (end - start).num_days();
    if days > MAX_DAYS {
        return Err(EwsError::msg(
            "ErrorTimeIntervalTooBig",
            format!("The requested time duration specified for FreeBusyViewOptions.TimeWindow is too long. The allowed limit = {MAX_DAYS} days; the actual limit = {days} days."),
        ));
    }
    if (end - start).num_minutes() < interval {
        return Err(EwsError::msg("ErrorInvalidMergedFreeBusyInterval", "The specified merged free/busy interval is not valid. Specify an interval that is less than the free/busy time window and  between 5 and 1440 minutes."));
    }
    Ok(Request { zone, start, end, interval, view, default_only: req.attr_bool("DefaultFreeBusyAccessOnly").unwrap_or(false), new_ver: ctx.ver >= Ver::EXCHANGE2012 })
}

// ------------------------------------------------------------------ one mailbox

struct Event {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    busy: BusyStatus,
    details: Option<Details>,
}

struct Details {
    id: String,
    subject: String,
    location: String,
    meeting: bool,
    recurring: bool,
    exception: bool,
    reminder: bool,
    private: bool,
    /// A private item the caller may not read: only `IsPrivate` is filled in.
    hidden: bool,
}

struct Result {
    view: u32,
    merged: Option<String>,
    events: Option<Vec<Event>>,
    /// The mailbox's stored working hours (`None`: it has none, the element is left out).
    working: Option<ex_store::WorkingHours>,
}

/// `FreeBusyPermission.DetermineAllowedAccess` for a requester that is not the owner.
async fn level(ctx: &Ctx, target: &Ctx, cal: &Folder, default_only: bool) -> R<Level> {
    let snap = ctx.snapshot().await?;
    let rights = if default_only {
        // `FreeBusyPermissionDefaultClientSecurityContext`: only the Default entry (or the Calendar fallback).
        let acl = target.store().folder_acl(cal.id).await?;
        match acl.iter().find(|a| a.trustee == ex_store::Trustee::Default) {
            Some(a) => a.rights,
            None => fr::FREE_BUSY_SIMPLE,
        }
    } else {
        let a = snap.mailbox_access(ctx.caller.id, target.acct.id);
        if a.owner || a.full_access {
            return Ok(Level::Owner);
        }
        snap.folder_access(Some(ctx.caller.id), target.acct.id, cal.id, Some(FolderRole::Calendar)).rights
    };
    Ok(if rights & fr::FREE_BUSY_DETAILED != 0 {
        Level::Detail
    } else if rights & fr::FREE_BUSY_SIMPLE != 0 {
        Level::Simple
    } else {
        Level::None
    })
}

fn digit(b: BusyStatus) -> char {
    match b {
        BusyStatus::Free => '0',
        BusyStatus::Tentative => '1',
        BusyStatus::Busy => '2',
        BusyStatus::OutOfOffice => '3',
        BusyStatus::WorkingElsewhere => '4',
    }
}

/// `MergedFreeBusy.MergedFreeBusyWeight`.
fn weight(c: char, new_ver: bool) -> i32 {
    match c {
        '3' => 4,
        '2' => 3,
        '1' => 2,
        '0' => 1,
        '4' if new_ver => 1,
        _ => 0,
    }
}

fn slots(req: &Request) -> usize {
    ((req.end - req.start).num_seconds() as f64 / 60.0 / req.interval as f64).ceil() as usize
}

/// `MergedFreeBusy.BuildMergedFreeBusyString` / `AddAppointmentToFreeBusyString`.
fn merged_string(req: &Request, events: &[Event], failed: bool) -> String {
    let n = slots(req);
    let mut v = vec![if failed { '5' } else { '0' }; n];
    if failed {
        return v.into_iter().collect();
    }
    let iv = req.interval as f64;
    for e in events {
        let from = (e.start - req.start).num_milliseconds() as f64 / 60000.0;
        let to = (e.end - req.start).num_milliseconds() as f64 / 60000.0;
        let mut first = (from.trunc() as i64) / req.interval;
        let mut last = (to / iv).trunc() as i64 - 1;
        if to % iv > 0.0 {
            last += 1;
        }
        first = first.max(0);
        last = last.min(n as i64 - 1);
        let c = digit(e.busy);
        for i in first..=last {
            let slot = &mut v[i as usize];
            if weight(*slot, req.new_ver) < weight(c, req.new_ver) {
                *slot = c;
            }
        }
    }
    v.into_iter().collect()
}

/// `InternalCalendarQuery.GetCalendarEvents` over the Calendar folder.
async fn events_of(target: &Ctx, cal: &Folder, req: &Request, view: u32, owner: bool) -> R<Vec<Event>> {
    let mut out: Vec<Event> = Vec::new();
    // Only the items that can intersect the window (store migration 0021); `ex_cal::expand` stays the exact test.
    for it in target.store().calendar_window(target.aid(), cal.id, req.start, req.end).await? {
        if !it.item_class.starts_with("IPM.Appointment") {
            continue;
        }
        let c = CalendarItem::from_props(&it.props);
        // Cancelled and declined meetings are not in the calendar of a real mailbox.
        if c.is_cancelled || c.my_response == Some(ResponseStatus::Declined) {
            continue;
        }
        for o in ex_cal::expand(&c, req.start, req.end) {
            let exc = o.exception.and_then(|i| c.exceptions.get(i));
            let busy = ex_cal::occurrence_busy(&c, &o);
            // A client older than Exchange 2012 does not know WorkingElsewhere.
            let busy = if !req.new_ver && busy == BusyStatus::WorkingElsewhere { BusyStatus::Free } else { busy };
            let details = (view & DETAILED == DETAILED).then(|| {
                let sens = exc.map_or(c.sensitivity, |e| e.sensitivity);
                let private = sens != Sensitivity::Normal;
                let hidden = private && !owner;
                let (subject, location) = exc.map_or((c.subject.clone(), c.location.clone()), |e| (e.subject.clone(), e.location.clone()));
                Details {
                    id: crate::ids::entry_id(&target.ids.guid, crate::ids::Kind::Item, it.id).iter().map(|b| format!("{b:02X}")).collect(),
                    subject,
                    location,
                    meeting: c.is_meeting,
                    recurring: c.recurrence.is_some(),
                    exception: exc.is_some(),
                    reminder: exc.map_or(c.reminder_minutes, |e| e.reminder_minutes).is_some(),
                    private,
                    hidden,
                }
            });
            out.push(Event { start: o.start, end: o.end, busy, details });
            if out.len() > MAX_EVENTS {
                return Err(failure_at(
                    target,
                    "ErrorResultSetTooBig",
                    "ResultSetTooBigException",
                    5006,
                    format!("The result set contains too many calendar entries. The allowed size = {MAX_EVENTS}; the actual size = {}.", out.len()),
                    54796,
                ));
            }
        }
    }
    out.sort_by_key(|e| (e.start, e.end));
    Ok(out)
}

/// `CalendarQuery.InternalGetCalendarData`.
async fn mailbox_result(ctx: &Ctx, target: &Ctx, req: &Request) -> R<Result> {
    let cal = target.store().folder_by_role(target.aid(), FolderRole::Calendar).await.map_err(|_| failure_at(ctx, "ErrorNoCalendar", "NoCalendarException", 5029, "The target user does not have a calendar.".into(), 56844))?;
    let lvl = if target.is_own() && !req.default_only { Level::Owner } else { level(ctx, target, &cal, req.default_only).await? };
    if lvl == Level::None {
        return Err(no_access(ctx));
    }
    let view = return_view(req.view, lvl);
    let events = events_of(target, &cal, req, view, lvl == Level::Owner).await?;
    let merged = (view & MERGED != 0).then(|| merged_string(req, &events, false));
    // The calendar-event array is part of the free/busy and detailed views only.
    let events = (view & FREE_BUSY != 0).then_some(events);
    let working = target.store().working_hours(target.aid()).await.ok().filter(|w| !w.is_default);
    Ok(Result { view, merged, events, working })
}

/// A distribution list: the merged view of its members (`MergedFreeBusy.MergeGroupMemberResults`).
async fn group_result(ctx: &Ctx, group: &ex_store::Group, req: &Request) -> R<Result> {
    let snap = ctx.snapshot().await?;
    let exp = snap.expand_group(group.id);
    // Users and contacts count towards the limit; nested groups are expanded.
    if exp.accounts.len() + exp.contacts.len() > MAX_GROUP_MEMBERS {
        return Err(failure_at(
            ctx,
            "ErrorFreeBusyDLLimitReached",
            "FreeBusyDLLimitReachedException",
            5043,
            format!("There are more users in the distribution list than the allowed size. The allowed size is = {MAX_GROUP_MEMBERS}."),
            62988,
        ));
    }
    let n = slots(req);
    let none = if req.new_ver { '5' } else { '4' };
    let mut acc = vec![none; n];
    let member = Request { zone: req.zone.clone(), start: req.start, end: req.end, interval: req.interval, view: MERGED, default_only: req.default_only, new_ver: req.new_ver };
    for id in &exp.accounts {
        let Some(a) = snap.account(*id) else { continue };
        if a.kind == AccountKind::Public {
            continue;
        }
        let Ok(acct) = ctx.store().account(a.id).await else { continue };
        let t = ctx.at(acct);
        let text = match mailbox_result(ctx, &t, &member).await {
            Ok(r) => r.merged.unwrap_or_default(),
            // A member that cannot be read has no data.
            Err(_) => merged_string(&member, &[], true),
        };
        for (i, c) in text.chars().enumerate().take(n) {
            if weight(acc[i], req.new_ver) < weight(c, req.new_ver) {
                acc[i] = c;
            }
        }
    }
    Ok(Result { view: MERGED, merged: Some(acc.into_iter().collect()), events: None, working: None })
}

// ------------------------------------------------------------------ output

fn local(zone: &Zone, t: DateTime<Utc>) -> String {
    zone.to_local(t).format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// A transition of the stored zone as `SerializableTimeZoneTime` (the stored date is `YYYY/MM/DD`: year (0 for the
/// yearly rule), month and day order).
fn write_transition(o: &mut Out, name: &str, t: &ex_store::ZoneTransition) {
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    let mut d = t.date.split('/').map(|p| p.trim().parse::<u32>().unwrap_or(0));
    let (year, month, order) = (d.next().unwrap_or(0), d.next().unwrap_or(0), d.next().unwrap_or(0));
    o.start(name, &[]);
    o.el("t:Bias", &t.bias.to_string());
    o.el("t:Time", if t.time.is_empty() { "00:00:00" } else { &t.time });
    o.el("t:DayOrder", &order.to_string());
    o.el("t:Month", &month.to_string());
    o.el("t:DayOfWeek", DAYS[t.day_of_week.clamp(0, 6) as usize]);
    if year != 0 {
        o.el("t:Year", &year.to_string());
    }
    o.end(name);
}

/// `WorkingHours` of a mailbox: its own time zone and the one working period.
fn write_working_hours(o: &mut Out, w: &ex_store::WorkingHours) {
    use ex_store::work_days as d;
    o.start("t:WorkingHours", &[]);
    o.start("t:TimeZone", &[]);
    o.el("t:Bias", &w.time_zone.bias.to_string());
    write_transition(o, "t:StandardTime", &w.time_zone.standard);
    write_transition(o, "t:DaylightTime", &w.time_zone.daylight);
    o.end("t:TimeZone");
    o.start("t:WorkingPeriodArray", &[]);
    o.start("t:WorkingPeriod", &[]);
    let names = [(d::SUNDAY, "Sunday"), (d::MONDAY, "Monday"), (d::TUESDAY, "Tuesday"), (d::WEDNESDAY, "Wednesday"), (d::THURSDAY, "Thursday"), (d::FRIDAY, "Friday"), (d::SATURDAY, "Saturday")];
    let days: Vec<&str> = names.iter().filter(|(b, _)| w.days & b != 0).map(|(_, n)| *n).collect();
    o.el("t:DayOfWeek", &days.join(" "));
    o.el("t:StartTimeInMinutes", &w.start_minutes.to_string());
    o.el("t:EndTimeInMinutes", &w.end_minutes.to_string());
    o.end("t:WorkingPeriod");
    o.end("t:WorkingPeriodArray");
    o.end("t:WorkingHours");
}

fn write_result(o: &mut Out, r: &Result, req: &Request) {
    o.start("m:FreeBusyView", &[]);
    o.el("t:FreeBusyViewType", view_name(r.view));
    if let Some(m) = &r.merged {
        o.el("t:MergedFreeBusy", m);
    }
    if let Some(events) = &r.events {
        o.start("t:CalendarEventArray", &[]);
        for e in events {
            o.start("t:CalendarEvent", &[]);
            o.el("t:StartTime", &local(&req.zone, e.start));
            o.el("t:EndTime", &local(&req.zone, e.end));
            o.el("t:BusyType", e.busy.ews_name());
            if let Some(d) = &e.details {
                o.start("t:CalendarEventDetails", &[]);
                if !d.hidden {
                    o.el("t:ID", &d.id);
                    o.el("t:Subject", &d.subject);
                    o.el("t:Location", &d.location);
                }
                o.bool_el("t:IsMeeting", !d.hidden && d.meeting);
                o.bool_el("t:IsRecurring", !d.hidden && d.recurring);
                o.bool_el("t:IsException", !d.hidden && d.exception);
                o.bool_el("t:IsReminderSet", !d.hidden && d.reminder);
                o.bool_el("t:IsPrivate", d.private);
                o.end("t:CalendarEventDetails");
            }
            o.end("t:CalendarEvent");
        }
        o.end("t:CalendarEventArray");
    }
    if let Some(w) = &r.working {
        write_working_hours(o, w);
    }
    o.end("m:FreeBusyView");
}

pub async fn get_user_availability(ctx: &Ctx, req: &Node) -> R<String> {
    let r = parse_request(ctx, req)?;
    let list = super::typed_children(req.m("MailboxDataArray"));
    if list.is_empty() {
        return Err(failure("ErrorMailboxDataArrayEmpty", "IdentityArrayEmptyException", 5001, "The MailboxData array is empty.".into()));
    }
    if list.len() > MAX_MAILBOXES {
        return Err(failure(
            "ErrorMailboxDataArrayTooBig",
            "IdentityArrayTooBigException",
            5002,
            format!("There are too many target users in the EmailAddress array. The allowed size = {MAX_MAILBOXES}; the actual size = {}.", list.len()),
        ));
    }
    let snap = ctx.snapshot().await?;
    let mut o = Out::new();
    o.start("m:GetUserAvailabilityResponse", &[("xmlns:m", NS_M), ("xmlns:t", NS_T)]);
    o.start("m:FreeBusyResponseArray", &[]);
    for m in list {
        let addr = m.t("Email").and_then(|e| e.t_text("Address")).map(str::trim).unwrap_or_default();
        let res: R<Result> = match snap.resolve(addr) {
            Some(Recipient::Mailbox(a)) if a.kind != AccountKind::Public => match ctx.store().account(a.id).await {
                Ok(acct) => mailbox_result(ctx, &ctx.at(acct), &r).await,
                Err(_) => Err(mailbox_not_found(ctx, addr)),
            },
            Some(Recipient::Group(g)) => group_result(ctx, &g, &r).await,
            _ => Err(mailbox_not_found(ctx, addr)),
        };
        o.start("m:FreeBusyResponse", &[]);
        match res {
            Ok(res) => {
                o.start("m:ResponseMessage", &[("ResponseClass", "Success")]);
                o.el("m:ResponseCode", "NoError");
                o.end("m:ResponseMessage");
                write_result(&mut o, &res, &r);
            }
            Err(e) => {
                error_message(&mut o, "ResponseMessage", &e);
                // Lab: a failed mailbox still has its FreeBusyView, of type None.
                o.start("m:FreeBusyView", &[]);
                o.el("t:FreeBusyViewType", "None");
                o.end("m:FreeBusyView");
            }
        }
        o.end("m:FreeBusyResponse");
    }
    o.end("m:FreeBusyResponseArray");
    o.end("m:GetUserAvailabilityResponse");
    Ok(o.finish())
}


#[cfg(test)]
mod slice_tests {
    use super::*;

    #[test]
    fn parse_time_survives_multibyte_text_at_byte_ten() {
        let zone = Zone::utc();
        // "2026-01-0" is 9 bytes; the two-byte "é" then covers bytes 9 and 10.
        for s in ["2026-01-0\u{e9}", "2026-01-0\u{feff}x", "2026-01-0\u{1f600}", "2026-01-\u{4e2d}\u{6587}"] {
            assert_eq!(parse_time(&zone, s), None, "{s}");
        }
        assert!(parse_time(&zone, "2026-01-01T09:00:00").is_some());
    }
}
