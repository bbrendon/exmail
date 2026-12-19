//! iTIP (RFC 5546) as pure functions, with the behaviour of Exchange's Calendar Attendant and meeting
//! messages (MS-OXOCAL).
//!
//! Organizer side: [`request`], [`request_occurrence`], [`cancel`], [`cancel_occurrence`] build the messages;
//! [`prepare_new`] / [`prepare_update`] do the bookkeeping (sequence, responses) before sending.
//!
//! Attendee side: [`process`] decides what an incoming message does to the recipient's calendar ([`Action`]);
//! [`respond`] / [`respond_occurrence`] answer a meeting (new `PARTSTAT`, busy status, `REPLY`);
//! [`counter`] / [`decline_counter`] propose and refuse new times.
//!
//! Ordering rules (RFC 5546 2.1.4, MS-OXOCAL "sequence"): a message is newer when its `SEQUENCE` is higher, or
//! equal with a later `DTSTAMP`; older or identical messages are ignored.

use crate::error::{Error, Result};
use crate::goid::{self, GlobalObjectId};
use crate::ical::map::{busy_from, busy_name, exception_of};
use crate::ical::{Calendar, ExportOptions, ImportOptions, Imported, Method, calendar_from_item, items_from_calendar, master_event_with_zones, occurrence_event, partstat_of};
use crate::series::Series;
use crate::tz::Zone;
use chrono::{DateTime, Utc};
use ex_pim::{Attendee, AttendeeDetail, AttendeeKind, BusyStatus, CalendarItem, Importance, Person, ResponseStatus};
use serde_json::json;
use std::cmp::Ordering;

// ------------------------------------------------------------------------------------- message classes

/// Item class of a meeting message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingMessageClass {
    /// `IPM.Schedule.Meeting.Request` (new, update, and counter-proposal answer).
    Request,
    /// `IPM.Schedule.Meeting.Canceled`.
    Canceled,
    /// `IPM.Schedule.Meeting.Resp.Pos` (accepted).
    ResponsePositive,
    /// `IPM.Schedule.Meeting.Resp.Neg` (declined).
    ResponseNegative,
    /// `IPM.Schedule.Meeting.Resp.Tent` (tentative; also counter proposals).
    ResponseTentative,
    /// `IPM.Schedule.Meeting.Notification.Publish`.
    Publish,
}

impl MeetingMessageClass {
    pub fn class_name(self) -> &'static str {
        match self {
            Self::Request => "IPM.Schedule.Meeting.Request",
            Self::Canceled => "IPM.Schedule.Meeting.Canceled",
            Self::ResponsePositive => "IPM.Schedule.Meeting.Resp.Pos",
            Self::ResponseNegative => "IPM.Schedule.Meeting.Resp.Neg",
            Self::ResponseTentative => "IPM.Schedule.Meeting.Resp.Tent",
            Self::Publish => "IPM.Schedule.Meeting.Notification.Publish",
        }
    }
    pub fn from_class_name(c: &str) -> Option<Self> {
        let c = c.trim();
        [Self::Request, Self::Canceled, Self::ResponsePositive, Self::ResponseNegative, Self::ResponseTentative, Self::Publish].into_iter().find(|k| {
            let n = k.class_name();
            c.eq_ignore_ascii_case(n) || (c.len() > n.len() && c.is_char_boundary(n.len()) && c[..n.len()].eq_ignore_ascii_case(n) && c.as_bytes()[n.len()] == b'.')
        })
    }
    /// The class of the message carrying `method` (for replies from the `PARTSTAT`).
    pub fn for_message(method: &Method, partstat: Option<&str>) -> Option<Self> {
        match method {
            Method::Request | Method::DeclineCounter | Method::Add => Some(Self::Request),
            Method::Cancel => Some(Self::Canceled),
            Method::Publish => Some(Self::Publish),
            Method::Reply | Method::Counter => Some(match partstat {
                Some("DECLINED") => Self::ResponseNegative,
                Some("ACCEPTED") => Self::ResponsePositive,
                _ => Self::ResponseTentative,
            }),
            _ => None,
        }
    }
}

/// `PidLidMeetingType` values (MS-OXOCAL 2.2.6.5).
// Lab: a new request is 1, every update
// sent through EWS is 0x10000 (also cancellations).
pub mod meeting_type {
    pub const EMPTY: u32 = 0;
    /// Initial request.
    pub const REQUEST: u32 = 0x0000_0001;
    /// Full update: attendees added, un-cancel, time or recurrence changed.
    pub const FULL: u32 = 0x0001_0000;
    /// Informational update.
    pub const INFO: u32 = 0x0002_0000;
    /// Silent update: the attendee's item changes without a message in the inbox.
    pub const SILENT: u32 = 0x0004_0000;
    /// A newer request or update arrived.
    pub const OUT_OF_DATE: u32 = 0x0008_0000;
    /// Delegator's copy.
    pub const DELEGATOR_COPY: u32 = 0x0010_0000;
}

/// The properties Exchange sets on a meeting message item (all in `PSETID_Meeting` / `PSETID_Appointment`):
/// the values a store item for the message carries, so MAPI, EWS and ActiveSync can present it.
#[derive(Debug, Clone, PartialEq)]
pub struct MeetingMessageProps {
    pub message_class: &'static str,
    /// `PidLidGlobalObjectId` (base64) of the instance the message is about.
    pub global_object_id: String,
    /// `PidLidCleanGlobalObjectId` (base64): the series / meeting id.
    pub clean_global_object_id: String,
    /// `PidLidMeetingType`.
    pub meeting_type: u32,
    pub start_whole: Option<DateTime<Utc>>,
    pub end_whole: Option<DateTime<Utc>>,
    pub location: String,
    pub is_recurring: bool,
    pub is_all_day: bool,
    /// `PidLidAppointmentSequence`.
    pub appointment_sequence: u32,
    /// `PidLidAppointmentSequenceTime` (the `DTSTAMP`).
    pub appointment_sequence_time: Option<DateTime<Utc>>,
    /// `PidLidAppointmentCounterProposal`: a reply that proposes a new time.
    pub counter_proposal: bool,
    pub proposed_start: Option<DateTime<Utc>>,
    pub proposed_end: Option<DateTime<Utc>>,
    /// `PidLidResponseStatus`-style value of the sender for replies (3 accepted, 4 declined, 2 tentative).
    pub response_status: Option<i64>,
    /// `PidTagImportance` of the message: the calendar item's for requests, updates and cancellations; normal for
    /// answers.
    pub importance: Importance,
}

fn goid_of(c: &CalendarItem, instance: Option<DateTime<Utc>>) -> (GlobalObjectId, GlobalObjectId) {
    let clean = c.global_object_id.as_deref().and_then(|g| GlobalObjectId::from_base64(g).ok()).unwrap_or_else(|| GlobalObjectId::from_uid(&goid::uid_of_item(c))).clean();
    let inst = match instance {
        Some(t) => clean.for_instance(Zone::for_item(c).to_local(t).date()),
        None => clean.clone(),
    };
    (inst, clean)
}

fn props_for(method: &Method, c: &CalendarItem, instance: Option<DateTime<Utc>>, mtype: u32, partstat: Option<&str>) -> Option<MeetingMessageProps> {
    let class = MeetingMessageClass::for_message(method, partstat)?;
    let (inst, clean) = goid_of(c, instance);
    Some(MeetingMessageProps {
        message_class: class.class_name(),
        global_object_id: inst.to_base64(),
        clean_global_object_id: clean.to_base64(),
        meeting_type: mtype,
        start_whole: c.start,
        end_whole: c.end,
        location: c.location.clone(),
        is_recurring: c.recurrence.is_some(),
        is_all_day: c.all_day,
        appointment_sequence: c.sequence,
        appointment_sequence_time: c.dtstamp,
        counter_proposal: *method == Method::Counter,
        proposed_start: None,
        proposed_end: None,
        response_status: match (method, partstat) {
            (Method::Reply | Method::Counter, Some("ACCEPTED")) => Some(3),
            (Method::Reply | Method::Counter, Some("DECLINED")) => Some(4),
            (Method::Reply, Some("TENTATIVE")) => Some(2),
            // A COUNTER is a MeetingResponse whose ResponseType follows its class (Resp.Tent otherwise).
            (Method::Counter, _) => Some(2),
            _ => None,
        },
        importance: if matches!(method, Method::Request | Method::Cancel) { c.importance } else { Importance::Normal },
    })
}

// ------------------------------------------------------------------------------------- messages

/// An iTIP message ready to be sent (see [`crate::imip`] for the MIME).
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub method: Method,
    pub calendar: Calendar,
    /// Sender address (organizer for REQUEST/CANCEL, the attendee for REPLY/COUNTER).
    pub from: String,
    pub to: Vec<String>,
    /// Subject in Outlook's wording ("Canceled: ...", "Accepted: ...").
    pub subject: String,
    pub class: MeetingMessageClass,
    pub props: MeetingMessageProps,
}

fn organizer_email(c: &CalendarItem) -> Result<String> {
    c.organizer.as_ref().map(|o| o.email.clone()).filter(|e| !e.is_empty()).ok_or_else(|| Error::invalid("meeting without organizer"))
}

fn recipients(c: &CalendarItem, org: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for a in &c.attendees {
        if !a.email.is_empty() && !a.email.eq_ignore_ascii_case(org) && !out.iter().any(|o| o.eq_ignore_ascii_case(&a.email)) {
            out.push(a.email.clone());
        }
    }
    out
}

fn export(opts: &ExportOptions, m: Method) -> ExportOptions {
    let mut o = opts.clone();
    // A request carries the meeting as the attendee's tentative copy (see `ExportOptions::request_status`).
    o.request_status = m == Method::Request;
    o.method = Some(m);
    o
}

/// Organizer sends a new or updated meeting to its attendees: the series with all exceptions. The item's
/// `sequence` and `dtstamp` are written as they are (see [`prepare_update`]). The subject is the item's: Exchange
/// adds no "Updated:" prefix (lab). The other prefixes (`Canceled: `, `Accepted: `, ...) are the English ones
/// of the sender's mailbox culture; Exchange localizes them with the culture of the sending mailbox.
pub fn request(item: &CalendarItem, is_update: bool, opts: &ExportOptions) -> Result<Message> {
    let org = organizer_email(item)?;
    let to = recipients(item, &org);
    if to.is_empty() {
        return Err(Error::invalid("meeting without attendees"));
    }
    let mut it = item.clone();
    it.is_cancelled = false;
    let calendar = calendar_from_item(&it, &export(opts, Method::Request));
    let mtype = if !is_update && item.sequence == 0 { meeting_type::REQUEST } else { meeting_type::FULL };
    let props = props_for(&Method::Request, item, None, mtype, None).unwrap();
    let subject = item.subject.clone();
    Ok(Message { method: Method::Request, calendar, from: org, to, subject, class: MeetingMessageClass::Request, props })
}

/// Organizer updates one occurrence of a series (a `RECURRENCE-ID` event only).
pub fn request_occurrence(item: &CalendarItem, original_start: DateTime<Utc>, opts: &ExportOptions) -> Result<Message> {
    let org = organizer_email(item)?;
    let o = export(opts, Method::Request);
    let (ev, tz) = occurrence_event(item, original_start, &o).ok_or_else(|| Error::invalid("no such occurrence"))?;
    let calendar = Calendar { prodid: String::new(), method: Some(Method::Request), events: vec![ev], timezones: tz, other: vec![] };
    let props = props_for(&Method::Request, item, Some(original_start), meeting_type::FULL, None).unwrap();
    Ok(Message { method: Method::Request, calendar, from: org.clone(), to: recipients(item, &org), subject: item.subject.clone(), class: MeetingMessageClass::Request, props })
}

/// Organizer cancels the whole meeting (series). `SEQUENCE` is the item's plus one.
pub fn cancel(item: &CalendarItem, opts: &ExportOptions) -> Result<Message> {
    let org = organizer_email(item)?;
    let mut it = item.clone();
    it.is_cancelled = true;
    it.sequence = item.sequence + 1;
    it.dtstamp = Some(opts.now);
    it.busy = BusyStatus::Free;
    it.reminder_minutes = None;
    // A cancellation carries the master only: the exceptions are cancelled with it.
    it.exceptions.clear();
    let mut calendar = calendar_from_item(&it, &export(opts, Method::Cancel));
    // The SUMMARY of the cancellation carries the subject prefix too (lab).
    for ev in &mut calendar.events {
        ev.summary = Some(format!("Canceled: {}", item.subject));
    }
    let props = props_for(&Method::Cancel, &it, None, meeting_type::FULL, None).unwrap();
    Ok(Message { method: Method::Cancel, calendar, from: org.clone(), to: recipients(item, &org), subject: format!("Canceled: {}", item.subject), class: MeetingMessageClass::Canceled, props })
}

/// Organizer cancels one occurrence of a series.
pub fn cancel_occurrence(item: &CalendarItem, original_start: DateTime<Utc>, opts: &ExportOptions) -> Result<Message> {
    let org = organizer_email(item)?;
    let mut it = item.clone();
    it.sequence = item.sequence + 1;
    it.dtstamp = Some(opts.now);
    it.is_cancelled = true;
    it.busy = BusyStatus::Free;
    it.reminder_minutes = None;
    let o = export(opts, Method::Cancel);
    let (mut ev, tz) = occurrence_event(&it, original_start, &o).ok_or_else(|| Error::invalid("no such occurrence"))?;
    ev.status = Some("CANCELLED".into());
    ev.transp = Some("TRANSPARENT".into());
    ev.alarms.clear();
    ev.summary = Some(format!("Canceled: {}", item.subject));
    let calendar = Calendar { prodid: String::new(), method: Some(Method::Cancel), events: vec![ev], timezones: tz, other: vec![] };
    let props = props_for(&Method::Cancel, &it, Some(original_start), meeting_type::FULL, None).unwrap();
    Ok(Message { method: Method::Cancel, calendar, from: org.clone(), to: recipients(item, &org), subject: format!("Canceled: {}", item.subject), class: MeetingMessageClass::Canceled, props })
}

fn attendee_pos(c: &CalendarItem, email: &str) -> Option<usize> {
    c.attendees.iter().position(|a| a.email.eq_ignore_ascii_case(email))
}

fn partstat_subject(r: ResponseStatus) -> &'static str {
    match r {
        ResponseStatus::Accepted => "Accepted",
        ResponseStatus::Declined => "Declined",
        _ => "Tentative",
    }
}

/// A `REPLY` event: the responding attendee, the comment, and the identity and times of the meeting.
// The reply of a lab Exchange SE (tests/live/cal_reply.py): ATTENDEE with PARTSTAT and CN only, COMMENT
// (the response body), the recurrence rule of a series, SUMMARY with the response prefix, TRANSP OPAQUE, STATUS
// CONFIRMED, BUSYSTATUS and INTENDEDSTATUS of the organizer's meeting; no ORGANIZER, DESCRIPTION or LOCATION.
fn reply_calendar(item: &CalendarItem, me: &str, response: ResponseStatus, comment: Option<&str>, occurrence: Option<DateTime<Utc>>, opts: &ExportOptions, method: Method) -> Result<Calendar> {
    let o = export(opts, method.clone());
    let mut base = item.clone();
    base.is_cancelled = false;
    base.importance = Importance::Normal;
    base.attendee_critical_change = Some(opts.now);
    base.busy = base.extra.get("intended_busy").and_then(|v| v.as_str()).and_then(busy_from).unwrap_or(if item.busy == BusyStatus::Free { BusyStatus::Free } else { BusyStatus::Busy });
    let (mut ev, tz) = match occurrence {
        Some(t) => occurrence_event(&base, t, &o).ok_or_else(|| Error::invalid("no such occurrence"))?,
        None => master_event_with_zones(&base, &o),
    };
    let pos = attendee_pos(item, me);
    let mut a = crate::ical::CalAddress::new(me);
    a.cn = pos.and_then(|i| Some(item.attendees[i].name.clone()).filter(|n| !n.is_empty()));
    a.partstat = Some(partstat_of(response).to_owned());
    if let Some(d) = item.attendee_details.iter().find(|d| d.email.eq_ignore_ascii_case(me)) {
        a.sent_by = d.sent_by.clone();
        a.cutype = d.cutype.clone();
    }
    ev.attendees = vec![a];
    ev.organizer = None;
    ev.description = None;
    ev.html_description = None;
    ev.location = None;
    ev.alarms.clear();
    ev.dtstamp = Some(opts.now);
    ev.status = Some("CONFIRMED".into());
    ev.transp = Some("OPAQUE".into());
    ev.summary = Some(format!("{}: {}", partstat_subject(response), item.subject));
    ev.comments = comment.filter(|c| !c.is_empty()).map(|c| vec![c.to_owned()]).unwrap_or_default();
    Ok(Calendar { prodid: String::new(), method: Some(method), events: vec![ev], timezones: tz, other: vec![] })
}

/// What [`respond`] produces.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    /// The attendee's updated item.
    pub item: CalendarItem,
    /// The `REPLY` to send to the organizer; `None` when the organizer asked for no response.
    pub reply: Option<Message>,
    /// A declined meeting leaves the calendar (Exchange moves it to Deleted Items).
    pub remove_item: bool,
}

fn busy_for(c: &CalendarItem, r: ResponseStatus) -> BusyStatus {
    let intended = c.extra.get("intended_busy").and_then(|v| v.as_str()).and_then(busy_from).unwrap_or(BusyStatus::Busy);
    match r {
        ResponseStatus::Accepted => if intended == BusyStatus::Tentative { BusyStatus::Busy } else { intended },
        ResponseStatus::Tentative => BusyStatus::Tentative,
        ResponseStatus::Declined => BusyStatus::Free,
        _ => c.busy,
    }
}

fn check_response(r: ResponseStatus) -> Result<()> {
    match r {
        ResponseStatus::Accepted | ResponseStatus::Tentative | ResponseStatus::Declined => Ok(()),
        _ => Err(Error::invalid("a response is accepted, tentative or declined")),
    }
}

/// The recipient `me` answers a meeting: accepted, tentative or declined. Updates the local item (response,
/// attendee entry, busy status: accepted takes the organizer's intended status, tentative is tentative, declined
/// is free and removes the item) and builds the `REPLY`.
pub fn respond(item: &CalendarItem, me: &str, response: ResponseStatus, comment: Option<&str>, opts: &ExportOptions) -> Result<Response> {
    check_response(response)?;
    let org = organizer_email(item)?;
    if org.eq_ignore_ascii_case(me) {
        return Err(Error::invalid("the organizer does not respond to its own meeting"));
    }
    let mut it = item.clone();
    it.my_response = Some(response);
    it.reply_time = Some(opts.now);
    it.busy = busy_for(item, response);
    let name = it.attendees.iter().find(|a| a.email.eq_ignore_ascii_case(me)).map(|a| a.name.clone()).unwrap_or_default();
    match attendee_pos(&it, me) {
        Some(i) => it.attendees[i].response = response,
        None => it.attendees.push(Attendee { name, email: me.to_owned(), kind: AttendeeKind::Required, response }),
    }
    set_detail(&mut it, me, |d| {
        d.reply_time = Some(opts.now);
        d.comment = comment.map(str::to_owned);
    });
    let reply = if item.response_requested == Some(false) {
        None
    } else {
        let calendar = reply_calendar(&it, me, response, comment, None, opts, Method::Reply)?;
        let ps = partstat_of(response);
        Some(Message { method: Method::Reply, calendar, from: me.to_owned(), to: vec![org], subject: format!("{}: {}", partstat_subject(response), item.subject), class: MeetingMessageClass::for_message(&Method::Reply, Some(ps)).unwrap(), props: props_for(&Method::Reply, &it, None, meeting_type::EMPTY, Some(ps)).unwrap() })
    };
    Ok(Response { item: it, reply, remove_item: response == ResponseStatus::Declined })
}

/// Answers one occurrence of a series; the series' own response is unchanged, the occurrence gets an exception
/// carrying the attendee's response.
pub fn respond_occurrence(item: &CalendarItem, original_start: DateTime<Utc>, me: &str, response: ResponseStatus, comment: Option<&str>, opts: &ExportOptions) -> Result<Response> {
    check_response(response)?;
    let org = organizer_email(item)?;
    let mut it = item.clone();
    set_occurrence_response(&mut it, original_start, me, response, opts.now, true).ok_or_else(|| Error::invalid("no such occurrence"))?;
    let reply = if item.response_requested == Some(false) {
        None
    } else {
        let calendar = reply_calendar(&it, me, response, comment, Some(original_start), opts, Method::Reply)?;
        let ps = partstat_of(response);
        Some(Message { method: Method::Reply, calendar, from: me.to_owned(), to: vec![org], subject: format!("{}: {}", partstat_subject(response), item.subject), class: MeetingMessageClass::for_message(&Method::Reply, Some(ps)).unwrap(), props: props_for(&Method::Reply, &it, Some(original_start), meeting_type::EMPTY, Some(ps)).unwrap() })
    };
    Ok(Response { item: it, reply, remove_item: false })
}

/// Records `response` of `who` for one occurrence (creating the exception when the occurrence is a plain one).
fn set_occurrence_response(it: &mut CalendarItem, original: DateTime<Utc>, who: &str, response: ResponseStatus, now: DateTime<Utc>, answering: bool) -> Option<()> {
    let series = Series::from_item(it).ok()?;
    let occ = series.occurrence_at(original)?;
    let idx = match occ.exception {
        Some(i) => i,
        None => {
            it.exceptions.push(ex_pim::CalendarException {
                original_start: Some(occ.original_start),
                start: Some(occ.start),
                end: Some(occ.end),
                all_day: occ.all_day,
                subject: it.subject.clone(),
                location: it.location.clone(),
                body: it.body.clone(),
                busy: it.busy,
                sensitivity: it.sensitivity,
                reminder_minutes: it.reminder_minutes,
                categories: it.categories.clone(),
                // The occurrence's embedded message is created by this save (CreationTime).
                created: Some(now),
                ..Default::default()
            });
            it.exceptions.len() - 1
        }
    };
    if it.exceptions[idx].attendees.is_empty() {
        it.exceptions[idx].attendees = it.attendees.clone();
    }
    let busy = busy_for(it, response);
    let x = &mut it.exceptions[idx];
    match x.attendees.iter_mut().find(|a| a.email.eq_ignore_ascii_case(who)) {
        Some(a) => a.response = response,
        None => x.attendees.push(Attendee { name: String::new(), email: who.to_owned(), kind: AttendeeKind::Required, response }),
    }
    x.busy = busy;
    if answering {
        x.reply_time = Some(now);
    }
    x.modified = Some(now);
    Some(())
}

fn set_detail(it: &mut CalendarItem, email: &str, f: impl FnOnce(&mut AttendeeDetail)) {
    let i = match it.attendee_details.iter().position(|d| d.email.eq_ignore_ascii_case(email)) {
        Some(i) => i,
        None => {
            it.attendee_details.push(AttendeeDetail { email: email.to_owned(), ..Default::default() });
            it.attendee_details.len() - 1
        }
    };
    f(&mut it.attendee_details[i]);
}

/// Attendee answers with a proposed new time (`COUNTER`). `response` is the answer it goes with (tentative or
/// decline, accept too): the PARTSTAT, the message class and the response type follow it.
// The proposal is a MeetingResponse of the answer's ResponseType (Resp.Pos / Resp.Neg / Resp.Tent,
// MeetingResponse.ResponseTypeToItemClass) with `SetTimeProposal` (AppointmentCounterProposal and the proposed times);
// VEvent writes it as METHOD:COUNTER with the PARTSTAT of its class (CalendarUtil.ParticipationStatusFromItemClass).
pub fn counter(item: &CalendarItem, me: &str, response: ResponseStatus, start: DateTime<Utc>, end: DateTime<Utc>, comment: Option<&str>, opts: &ExportOptions) -> Result<Message> {
    let org = organizer_email(item)?;
    if item.allow_new_time_proposal == Some(false) {
        return Err(Error::invalid("the organizer does not allow new time proposals"));
    }
    let mut proposed = item.clone();
    proposed.start = Some(start);
    proposed.end = Some(end);
    proposed.recurrence = None;
    proposed.exceptions.clear();
    proposed.deleted_occurrences.clear();
    let response = if matches!(response, ResponseStatus::Accepted | ResponseStatus::Tentative | ResponseStatus::Declined) { response } else { ResponseStatus::Tentative };
    let ps = partstat_of(response);
    let calendar = reply_calendar(&proposed, me, response, comment, None, opts, Method::Counter)?;
    let mut props = props_for(&Method::Counter, item, None, meeting_type::EMPTY, Some(ps)).unwrap();
    props.counter_proposal = true;
    props.proposed_start = Some(start);
    props.proposed_end = Some(end);
    let class = MeetingMessageClass::for_message(&Method::Counter, Some(ps)).unwrap();
    Ok(Message { method: Method::Counter, calendar, from: me.to_owned(), to: vec![org], subject: format!("New Time Proposed: {}", item.subject), class, props })
}

fn response_of_attendee(item: &CalendarItem, me: &str) -> ResponseStatus {
    attendee_pos(item, me).map(|i| item.attendees[i].response).filter(|r| matches!(r, ResponseStatus::Accepted | ResponseStatus::Tentative | ResponseStatus::Declined)).unwrap_or(ResponseStatus::Tentative)
}

/// Organizer refuses a proposal (`DECLINECOUNTER`).
pub fn decline_counter(item: &CalendarItem, attendee: &str, comment: Option<&str>, opts: &ExportOptions) -> Result<Message> {
    let org = organizer_email(item)?;
    let o = export(opts, Method::DeclineCounter);
    let (mut ev, tz) = master_event_with_zones(item, &o);
    let mut a = crate::ical::CalAddress::new(attendee);
    a.partstat = Some(partstat_of(response_of_attendee(item, attendee)).to_owned());
    ev.attendees = vec![a];
    ev.alarms.clear();
    ev.dtstamp = Some(opts.now);
    if let Some(c) = comment.filter(|c| !c.is_empty()) {
        ev.comments = vec![c.to_owned()];
    }
    let calendar = Calendar { prodid: String::new(), method: Some(Method::DeclineCounter), events: vec![ev], timezones: tz, other: vec![] };
    let props = props_for(&Method::DeclineCounter, item, None, meeting_type::INFO, None).unwrap();
    Ok(Message { method: Method::DeclineCounter, calendar, from: org, to: vec![attendee.to_owned()], subject: format!("Meeting time proposal declined: {}", item.subject), class: MeetingMessageClass::Request, props })
}

// ------------------------------------------------------------------------------------- organizer bookkeeping

/// True when the change needs attendees to answer again: time, duration, all-day flag, recurrence pattern or
/// zone changed (MS-OXOCAL "critical change"). Changes to subject, location, body, attendee list and single
/// exceptions are informational.
pub fn is_critical_change(old: &CalendarItem, new: &CalendarItem) -> bool {
    old.start != new.start || old.end != new.end || old.all_day != new.all_day || old.recurrence != new.recurrence || old.timezone != new.timezone
}

/// A meeting the organizer is about to send for the first time: ids, organizer, response state.
pub fn prepare_new(mut item: CalendarItem, organizer: Person, now: DateTime<Utc>) -> CalendarItem {
    if item.global_object_id.is_none() && item.uid.is_empty() {
        let g = GlobalObjectId::new_random(now);
        item.uid = g.uid();
        item.global_object_id = Some(g.to_base64());
    } else if item.global_object_id.is_none() {
        item.global_object_id = Some(GlobalObjectId::from_uid(&item.uid).to_base64());
    } else if item.uid.is_empty() {
        item.uid = goid::uid_of_item(&item);
    }
    item.organizer = Some(organizer);
    item.is_meeting = true;
    item.is_received = false;
    item.meeting_request_sent = true;
    item.my_response = Some(ResponseStatus::Organizer);
    item.sequence = 0;
    item.dtstamp = Some(now);
    for a in &mut item.attendees {
        if a.response == ResponseStatus::Unknown {
            a.response = ResponseStatus::NotResponded;
        }
    }
    item
}

/// The organizer's edit of a sent meeting. Every send of a meeting that went out before raises `SEQUENCE` (and
/// `AppointmentSequenceNumber`) and resets the attendees' responses (they have to answer again), whether the
/// change is critical or not; the update gets a new `DTSTAMP`.
pub fn prepare_update(old: &CalendarItem, mut edited: CalendarItem, now: DateTime<Utc>) -> CalendarItem {
    edited.dtstamp = Some(now);
    edited.sequence = if old.meeting_request_sent { old.sequence + 1 } else { old.sequence };
    edited.meeting_request_sent = true;
    for a in &mut edited.attendees {
        a.response = ResponseStatus::NotResponded;
    }
    for x in &mut edited.exceptions {
        for a in &mut x.attendees {
            a.response = ResponseStatus::NotResponded;
        }
    }
    for d in &mut edited.attendee_details {
        d.reply_time = None;
        d.proposed_start = None;
        d.proposed_end = None;
    }
    edited
}

// ------------------------------------------------------------------------------------- processing

/// Who is processing and how.
#[derive(Debug, Clone)]
pub struct ProcessContext {
    /// Addresses of the recipient mailbox (primary and aliases).
    pub me: Vec<String>,
    /// Authenticated sender of the carrying message, when known: updates and cancellations must come from the
    /// organizer, replies from an attendee. `None` disables the check (use only for trusted local delivery).
    pub sender: Option<String>,
    pub now: DateTime<Utc>,
    /// Zone for floating times and dates.
    pub default_zone: Zone,
    /// Delete a cancelled meeting (resource mailboxes) instead of marking it cancelled (users: Exchange default).
    pub remove_cancelled: bool,
    /// A reply from somebody not on the attendee list adds them (Exchange behaviour).
    pub add_unknown_responders: bool,
    /// New requests land as tentative (user mailboxes); resource mailboxes decide themselves.
    pub tentative_on_request: bool,
    /// The files the carrying message has besides its calendar part: a request puts them on the calendar item.
    pub attachments: Vec<ex_pim::PimAttachment>,
}

impl ProcessContext {
    pub fn new(me: &[&str], now: DateTime<Utc>, default_zone: Zone) -> ProcessContext {
        ProcessContext { me: me.iter().map(|s| s.to_string()).collect(), sender: None, now, default_zone, remove_cancelled: false, add_unknown_responders: true, tentative_on_request: true, attachments: Vec::new() }
    }
    fn is_me(&self, email: &str) -> bool {
        self.me.iter().any(|m| m.eq_ignore_ascii_case(email.trim()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IgnoreReason {
    /// Lower `SEQUENCE`, or the same with an older `DTSTAMP`.
    Stale,
    /// Same `SEQUENCE` and `DTSTAMP` as what is stored.
    Duplicate,
    /// A reply to an older version of the meeting.
    Outdated,
    NoMatchingItem,
    NoSuchOccurrence,
    /// The sender is not the organizer of the item (update or cancel) / not an attendee (reply).
    Unauthorized,
    /// The recipient is the organizer (own request echoed back) or the item is the organizer's copy.
    OwnMessage,
    UnknownAttendee,
    /// Nothing to do (e.g. a reply that changes nothing, `DECLINECOUNTER`).
    Informational,
    UnsupportedMethod(String),
    /// The message has no event.
    Empty,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// New item in the recipient's calendar (tentative for requests).
    Create(CalendarItem),
    /// `existing[index]` becomes `item`.
    Replace { index: usize, item: CalendarItem },
    /// `existing[index]` is removed (cancelled meeting on a resource mailbox).
    Delete { index: usize },
    /// The attendee asked for the meeting to be sent again (`REFRESH`).
    Resend { index: usize, to: String },
    Ignore(IgnoreReason),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub uid: String,
    pub method: Method,
    pub action: Action,
    /// Properties for the meeting-message item of this message, when the method is one Exchange stores as one.
    pub message: Option<MeetingMessageProps>,
    /// A time-critical update, so the recipient must answer again.
    pub critical: bool,
    /// Reply that changed the organizer's item: the attendee and its new response.
    pub reply_from: Option<(String, ResponseStatus)>,
    pub warnings: Vec<String>,
}

/// Newer / equal / older by `SEQUENCE`, then by the time of the change (within one second is the same change).
pub fn compare_versions(incoming: (u32, Option<DateTime<Utc>>), stored: (u32, Option<DateTime<Utc>>)) -> Ordering {
    match incoming.0.cmp(&stored.0) {
        Ordering::Equal => match (incoming.1, stored.1) {
            (None, _) => Ordering::Greater,
            (Some(_), None) => Ordering::Equal,
            (Some(a), Some(b)) if (a - b).num_milliseconds().abs() > 1000 => a.cmp(&b),
            _ => Ordering::Equal,
        },
        o => o,
    }
}

/// [`compare_versions`] of an incoming request or cancellation against the stored item, with the rule for a
/// recurring message that finds a single item.
fn compare_to_item(incoming: &CalendarItem, stored: &CalendarItem) -> Ordering {
    if incoming.sequence == stored.sequence && incoming.recurrence.is_some() && stored.recurrence.is_none() {
        return Ordering::Greater;
    }
    compare_versions(version(incoming), version(stored))
}

fn version(c: &CalendarItem) -> (u32, Option<DateTime<Utc>>) {
    (c.sequence, c.dtstamp)
}

/// Index of the existing item for a meeting: same UID, or the same GlobalObjectId ignoring instance dates.
pub fn find_existing(existing: &[CalendarItem], incoming: &CalendarItem) -> Option<usize> {
    let want = GlobalObjectId::from_uid(&goid::uid_of_item(incoming));
    existing.iter().position(|e| {
        let uid = goid::uid_of_item(e);
        !uid.is_empty() && (uid == goid::uid_of_item(incoming) || GlobalObjectId::from_uid(&uid).same_meeting(&want))
    })
}

fn intended_busy(c: &CalendarItem) -> BusyStatus {
    c.extra.get("intended_busy").and_then(|v| v.as_str()).and_then(busy_from).unwrap_or(if c.busy == BusyStatus::Tentative { BusyStatus::Busy } else { c.busy })
}

fn mark_me(c: &mut CalendarItem, ctx: &ProcessContext, response: ResponseStatus) {
    if let Some(a) = c.attendees.iter_mut().find(|a| ctx.is_me(&a.email)) {
        a.response = response;
    }
}

fn new_received(imp: &Imported, ctx: &ProcessContext) -> CalendarItem {
    let mut c = imp.item.clone();
    c.is_meeting = true;
    c.is_received = true;
    c.is_cancelled = false;
    c.meeting_request_sent = false;
    let intended = intended_busy(&c);
    c.extra.insert("intended_busy".into(), json!(busy_name(intended)));
    c.busy = if ctx.tentative_on_request && intended != BusyStatus::Free { BusyStatus::Tentative } else { intended };
    c.my_response = Some(ResponseStatus::NotResponded);
    mark_me(&mut c, ctx, ResponseStatus::NotResponded);
    c
}

fn same_day_or_instant(zone: &Zone, a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
    a == b || zone.to_local(a).date() == zone.to_local(b).date()
}

fn process_request(imp: &Imported, existing: &[CalendarItem], ctx: &ProcessContext, out: &mut Outcome) {
    let incoming = &imp.item;
    let org = incoming.organizer.as_ref().map(|o| o.email.clone()).unwrap_or_default();
    if !org.is_empty() && ctx.is_me(&org) {
        out.action = Action::Ignore(IgnoreReason::OwnMessage);
        return;
    }
    let Some(idx) = find_existing(existing, incoming) else {
        out.message = props_for(&Method::Request, incoming, imp.recurrence_id, meeting_type::REQUEST, None);
        out.action = Action::Create(new_received(imp, ctx));
        return;
    };
    let old = &existing[idx];
    let mtype_old = props_for(&Method::Request, old, imp.recurrence_id, meeting_type::OUT_OF_DATE, None);
    if !old.is_received && old.organizer.as_ref().is_some_and(|o| ctx.is_me(&o.email)) {
        out.action = Action::Ignore(IgnoreReason::OwnMessage);
        return;
    }
    if let (Some(s), Some(o)) = (&ctx.sender, &old.organizer)
        && !o.email.is_empty() && !o.email.eq_ignore_ascii_case(s) {
            out.action = Action::Ignore(IgnoreReason::Unauthorized);
            return;
        }
    if compare_to_item(incoming, old) == Ordering::Less {
        out.message = mtype_old;
        out.action = Action::Ignore(IgnoreReason::Stale);
        return;
    }
    // Single occurrence update.
    if let Some(rid) = imp.recurrence_id {
        let mut item = old.clone();
        let zone = Zone::for_item(old);
        let Ok(series) = Series::from_item(old) else {
            // The stored item is not recurring: the message is about the single meeting only if it is that day.
            if old.start.is_some_and(|s| same_day_or_instant(&zone, s, rid)) {
                let mut whole = imp.clone();
                whole.recurrence_id = None;
                return process_request(&whole, existing, ctx, out);
            }
            out.action = Action::Ignore(IgnoreReason::NoSuchOccurrence);
            return;
        };
        if !series.generates(rid) && !old.exceptions.iter().any(|x| x.original_start.is_some_and(|o| same_day_or_instant(&zone, o, rid))) {
            out.action = Action::Ignore(IgnoreReason::NoSuchOccurrence);
            return;
        }
        let x = exception_of(old, incoming, rid);
        item.exceptions.retain(|e| !e.original_start.is_some_and(|o| same_day_or_instant(&zone, o, rid)));
        item.deleted_occurrences.retain(|o| !same_day_or_instant(&zone, *o, rid));
        item.exceptions.push(x);
        item.sequence = incoming.sequence;
        item.dtstamp = incoming.dtstamp;
        out.critical = old.exceptions.iter().find(|e| e.original_start.is_some_and(|o| same_day_or_instant(&zone, o, rid))).is_none_or(|e| e.start != incoming.start || e.end != incoming.end);
        out.message = props_for(&Method::Request, &item, Some(rid), if out.critical { meeting_type::FULL } else { meeting_type::INFO }, None);
        out.action = Action::Replace { index: idx, item };
        return;
    }
    // Whole meeting update.
    let critical = is_critical_change(old, incoming) || old.is_cancelled;
    let mut item = imp.item.clone();
    item.is_meeting = true;
    item.is_received = true;
    item.is_cancelled = false;
    item.meeting_request_sent = false;
    // Local state of the recipient survives updates.
    item.reminder_minutes = old.reminder_minutes;
    if !old.categories.is_empty() {
        item.categories = old.categories.clone();
    }
    let mut extra = old.extra.clone();
    for (k, v) in &incoming.extra {
        extra.insert(k.clone(), v.clone());
    }
    item.extra = extra;
    let intended = intended_busy(&item);
    item.extra.insert("intended_busy".into(), json!(busy_name(intended)));
    if critical {
        item.busy = if ctx.tentative_on_request && intended != BusyStatus::Free { BusyStatus::Tentative } else { intended };
        item.my_response = Some(ResponseStatus::NotResponded);
        mark_me(&mut item, ctx, ResponseStatus::NotResponded);
    } else {
        item.busy = old.busy;
        item.my_response = old.my_response;
        if let Some(r) = old.my_response {
            mark_me(&mut item, ctx, r);
        }
    }
    out.critical = critical;
    out.message = props_for(&Method::Request, &item, None, if critical || !incoming.attendees.iter().all(|a| old.attendees.iter().any(|o| o.email.eq_ignore_ascii_case(&a.email))) { meeting_type::FULL } else { meeting_type::INFO }, None);
    out.action = Action::Replace { index: idx, item };
}

fn process_cancel(imp: &Imported, existing: &[CalendarItem], ctx: &ProcessContext, out: &mut Outcome) {
    let incoming = &imp.item;
    let Some(idx) = find_existing(existing, incoming) else {
        out.action = Action::Ignore(IgnoreReason::NoMatchingItem);
        return;
    };
    let old = &existing[idx];
    out.message = props_for(&Method::Cancel, incoming, imp.recurrence_id, meeting_type::FULL, None);
    if let (Some(s), Some(o)) = (&ctx.sender, &old.organizer)
        && !o.email.is_empty() && !o.email.eq_ignore_ascii_case(s) {
            out.action = Action::Ignore(IgnoreReason::Unauthorized);
            return;
        }
    if !old.is_received && old.organizer.as_ref().is_some_and(|o| ctx.is_me(&o.email)) {
        out.action = Action::Ignore(IgnoreReason::OwnMessage);
        return;
    }
    // A cancellation is stale only when it is older than what is stored; the same sequence is fine.
    if compare_to_item(incoming, old) == Ordering::Less {
        out.action = Action::Ignore(IgnoreReason::Stale);
        return;
    }
    if let Some(rid) = imp.recurrence_id {
        let zone = Zone::for_item(old);
        if old.recurrence.is_none() {
            if old.start.is_some_and(|s| same_day_or_instant(&zone, s, rid)) {
                return cancel_whole(old, idx, incoming, ctx, out);
            }
            out.action = Action::Ignore(IgnoreReason::NoSuchOccurrence);
            return;
        }
        let Ok(series) = Series::from_item(old) else {
            out.action = Action::Ignore(IgnoreReason::NoSuchOccurrence);
            return;
        };
        let known_exception = old.exceptions.iter().any(|e| e.original_start.is_some_and(|o| same_day_or_instant(&zone, o, rid)));
        if !series.generates(rid) && !known_exception {
            out.action = Action::Ignore(IgnoreReason::NoSuchOccurrence);
            return;
        }
        let mut item = old.clone();
        item.exceptions.retain(|e| !e.original_start.is_some_and(|o| same_day_or_instant(&zone, o, rid)));
        if !item.deleted_occurrences.iter().any(|o| same_day_or_instant(&zone, *o, rid)) {
            item.deleted_occurrences.push(rid);
        }
        item.sequence = incoming.sequence.max(old.sequence);
        item.dtstamp = incoming.dtstamp.or(old.dtstamp);
        out.action = Action::Replace { index: idx, item };
        return;
    }
    cancel_whole(old, idx, incoming, ctx, out);
}

fn cancel_whole(old: &CalendarItem, idx: usize, incoming: &CalendarItem, ctx: &ProcessContext, out: &mut Outcome) {
    if ctx.remove_cancelled {
        out.action = Action::Delete { index: idx };
        return;
    }
    let mut item = old.clone();
    item.is_cancelled = true;
    item.busy = BusyStatus::Free;
    if !incoming.subject.is_empty() {
        item.subject = incoming.subject.clone();
    }
    item.sequence = incoming.sequence.max(old.sequence);
    item.dtstamp = incoming.dtstamp.or(old.dtstamp);
    out.action = Action::Replace { index: idx, item };
}

/// A response on the organizer's item: the attendee's response type and reply time; `counter` for a COUNTER, whose
/// proposal (DTSTART / DTEND of the incoming event) is recorded on the attendee as well.
fn process_reply(imp: &Imported, existing: &[CalendarItem], ctx: &ProcessContext, out: &mut Outcome, counter: bool) {
    let incoming = &imp.item;
    let Some(idx) = find_existing(existing, incoming) else {
        out.action = Action::Ignore(IgnoreReason::NoMatchingItem);
        return;
    };
    let old = &existing[idx];
    if old.is_received || old.organizer.as_ref().is_some_and(|o| !ctx.is_me(&o.email)) {
        out.action = Action::Ignore(IgnoreReason::OwnMessage);
        return;
    }
    if incoming.sequence < old.sequence {
        out.action = Action::Ignore(IgnoreReason::Outdated);
        return;
    }
    let mut item = old.clone();
    let zone = Zone::for_item(old);
    let reply_time = incoming.dtstamp.unwrap_or(ctx.now);
    let mut applied: Option<(String, ResponseStatus)> = None;
    let comment = incoming.extra.get("ical_comment").and_then(|v| v.as_str()).map(str::to_owned);
    let partstat_raw: Option<String> = incoming.attendees.first().map(|a| a.response).map(|r| partstat_of(r).to_owned());
    for a in &incoming.attendees {
        let mut a = a.clone();
        // A COUNTER of NEEDS-ACTION is a Resp.Tent (CalendarUtil.ItemClassFromParticipationStatus), the
        // response type the organizer's attendee gets.
        if counter && matches!(a.response, ResponseStatus::Unknown | ResponseStatus::NotResponded) {
            a.response = ResponseStatus::Tentative;
        }
        let a = &a;
        let detail = incoming.attendee_details.iter().find(|d| d.email.eq_ignore_ascii_case(&a.email));
        if let Some(s) = &ctx.sender
            && !a.email.eq_ignore_ascii_case(s) && !detail.and_then(|d| d.sent_by.as_deref()).is_some_and(|b| b.eq_ignore_ascii_case(s)) {
                out.warnings.push(format!("reply for {} sent by {s}: ignored", a.email));
                continue;
            }
        if a.response == ResponseStatus::Unknown || (a.response == ResponseStatus::NotResponded && detail.is_none_or(|d| d.delegated_to.is_empty())) {
            continue;
        }
        let known = attendee_pos(&item, &a.email).is_some();
        if !known {
            if !ctx.add_unknown_responders {
                out.action = Action::Ignore(IgnoreReason::UnknownAttendee);
                return;
            }
            item.attendees.push(Attendee { name: a.name.clone(), email: a.email.clone(), kind: AttendeeKind::Optional, response: ResponseStatus::NotResponded });
        }
        // Replies older than the one on record are stale.
        // Out of date only when the response is earlier than the
        // attendee's reply time by more than Util.DateTimeComparisonRange (1 s); an equal one is applied.
        if item.attendee_details.iter().find(|d| d.email.eq_ignore_ascii_case(&a.email)).and_then(|d| d.reply_time).is_some_and(|t| (t - reply_time).num_milliseconds() > 1000) && imp.recurrence_id.is_none() {
            continue;
        }
        if let Some(rid) = imp.recurrence_id {
            if set_occurrence_response(&mut item, rid, &a.email, a.response, ctx.now, false).is_none() {
                out.action = Action::Ignore(IgnoreReason::NoSuchOccurrence);
                return;
            }
        } else if let Some(i) = attendee_pos(&item, &a.email) {
            item.attendees[i].response = a.response;
        }
        set_detail(&mut item, &a.email, |d| {
            d.reply_time = Some(reply_time);
            d.comment = comment.clone();
            // A proposal sets RecipientProposed and the proposed
            // start and end on the attendee; a response without one resets them.
            if counter {
                d.proposed_start = incoming.start;
                d.proposed_end = incoming.end;
            } else if imp.recurrence_id.is_none() {
                d.proposed_start = None;
                d.proposed_end = None;
            }
            if let Some(src) = detail {
                d.delegated_to = src.delegated_to.clone();
                d.sent_by = src.sent_by.clone().or(d.sent_by.take());
            }
        });
        if let Some(src) = detail {
            for to in &src.delegated_to {
                if attendee_pos(&item, to).is_none() {
                    item.attendees.push(Attendee { name: String::new(), email: to.clone(), kind: AttendeeKind::Required, response: ResponseStatus::NotResponded });
                    set_detail(&mut item, to, |d| d.delegated_from = vec![a.email.clone()]);
                }
            }
        }
        applied = Some((a.email.clone(), a.response));
    }
    let _ = &zone;
    out.message = props_for(&Method::Reply, incoming, imp.recurrence_id, meeting_type::EMPTY, partstat_raw.as_deref());
    match applied {
        Some(r) => {
            out.reply_from = Some(r);
            out.action = Action::Replace { index: idx, item };
        }
        None => out.action = Action::Ignore(IgnoreReason::Informational),
    }
}

/// A proposed new time: a response like a REPLY (the attendee's response type from the PARTSTAT) that also records
/// the proposal on the attendee. The meeting itself is unchanged.
fn process_counter(imp: &Imported, existing: &[CalendarItem], ctx: &ProcessContext, out: &mut Outcome) {
    let incoming = &imp.item;
    let Some(idx) = find_existing(existing, incoming) else {
        out.action = Action::Ignore(IgnoreReason::NoMatchingItem);
        return;
    };
    let old = &existing[idx];
    if old.is_received {
        out.action = Action::Ignore(IgnoreReason::OwnMessage);
        return;
    }
    let who = incoming.attendees.first().map(|a| a.email.clone()).unwrap_or_default();
    // A responder not on the list is added as an optional attendee
    // (process_reply does it); only a sender that is not the proposer is refused.
    if who.is_empty() || ctx.sender.as_ref().is_some_and(|s| !s.eq_ignore_ascii_case(&who)) {
        out.action = Action::Ignore(IgnoreReason::Unauthorized);
        return;
    }
    if old.allow_new_time_proposal == Some(false) {
        out.action = Action::Ignore(IgnoreReason::Unauthorized);
        return;
    }
    process_reply(imp, existing, ctx, out, true);
    let partstat = incoming.attendees.first().map(|a| partstat_of(a.response)).filter(|p| *p != "NEEDS-ACTION").unwrap_or("TENTATIVE");
    // The message keeps the meeting's own times; the proposal is in the proposed start and end.
    let mut p = props_for(&Method::Counter, old, imp.recurrence_id, meeting_type::EMPTY, Some(partstat));
    if let Some(p) = &mut p {
        p.proposed_start = incoming.start;
        p.proposed_end = incoming.end;
    }
    out.message = p;
}

fn process_publish(imp: &Imported, existing: &[CalendarItem], out: &mut Outcome) {
    let incoming = &imp.item;
    match find_existing(existing, incoming) {
        None => {
            let mut c = incoming.clone();
            c.is_meeting = false;
            c.is_received = false;
            out.action = Action::Create(c);
        }
        Some(idx) => match compare_versions(version(incoming), version(&existing[idx])) {
            Ordering::Greater => {
                let mut c = incoming.clone();
                c.is_meeting = false;
                out.action = Action::Replace { index: idx, item: c };
            }
            Ordering::Equal => out.action = Action::Ignore(IgnoreReason::Duplicate),
            Ordering::Less => out.action = Action::Ignore(IgnoreReason::Stale),
        },
    }
}

/// Decides what an incoming iTIP message does to the recipient's calendar. `existing` are the recipient's
/// calendar items (or at least those with the UIDs in the message). Pure: apply the returned [`Action`]s.
pub fn process(cal: &Calendar, existing: &[CalendarItem], ctx: &ProcessContext) -> Vec<Outcome> {
    let method = cal.method.clone().unwrap_or(Method::Publish);
    let mut items = items_from_calendar(cal, &ImportOptions::new(ctx.default_zone.clone(), ctx.now));
    if method == Method::Request {
        for imp in &mut items {
            imp.item.attachments = ctx.attachments.clone();
        }
    }
    if items.is_empty() {
        return vec![Outcome { uid: String::new(), method, action: Action::Ignore(IgnoreReason::Empty), message: None, critical: false, reply_from: None, warnings: vec![] }];
    }
    let mut results = vec![];
    for imp in &items {
        let mut out = Outcome { uid: imp.item.uid.clone(), method: method.clone(), action: Action::Ignore(IgnoreReason::Informational), message: None, critical: false, reply_from: None, warnings: imp.warnings.clone() };
        match &method {
            Method::Request => process_request(imp, existing, ctx, &mut out),
            Method::Cancel => process_cancel(imp, existing, ctx, &mut out),
            Method::Reply => process_reply(imp, existing, ctx, &mut out, false),
            Method::Counter => process_counter(imp, existing, ctx, &mut out),
            Method::Publish => process_publish(imp, existing, &mut out),
            Method::DeclineCounter => {
                out.message = props_for(&method, &imp.item, None, meeting_type::INFO, None);
                out.action = Action::Ignore(IgnoreReason::Informational);
            }
            Method::Refresh => match find_existing(existing, &imp.item) {
                Some(index) if !existing[index].is_received => {
                    let to = imp.item.attendees.first().map(|a| a.email.clone()).unwrap_or_default();
                    out.action = if to.is_empty() || attendee_pos(&existing[index], &to).is_none() { Action::Ignore(IgnoreReason::Unauthorized) } else { Action::Resend { index, to } };
                }
                Some(_) => out.action = Action::Ignore(IgnoreReason::OwnMessage),
                None => out.action = Action::Ignore(IgnoreReason::NoMatchingItem),
            },
            other => out.action = Action::Ignore(IgnoreReason::UnsupportedMethod(other.as_str().to_owned())),
        }
        results.push(out);
    }
    results
}
