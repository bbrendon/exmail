//! Meeting messages and meeting calendar items submitted over MAPI.
//!
//! Outlook builds the meeting message itself (`IPM.Schedule.Meeting.Request`, `.Canceled`, `.Resp.*`) from the
//! calendar item and submits it; Exchange's transport then delivers it (TNEF inside the organization, iCalendar
//! to the outside). Here a meeting reaches an internal mailbox as an iTIP message (the Calendar Attendant of
//! `ex-assist` works on that), so the submitted MAPI message is turned into the organizer's or the attendee's
//! `ex-assist` operation and the iTIP message goes out through `ex_assist::organizer::Outbox` / the host.
//!
//! The store does nothing meeting specific on `RopSubmitMessage` (`MapiMessage.Submit`): the sender's
//! calendar item is the client's own write. The organizer-side bookkeeping (sequence numbers, response tracking,
//! `MeetingRequestWasSent`) is `CalendarItemBase.SendMeetingMessages` / `CancelMeeting`, answers are
//! `CalendarItemBase.RespondToMeetingRequest`; they are what `ex_assist::organizer` and `ex_cal::itip` port.

use crate::env::Env;
use crate::named_defs as nd;
use crate::named::NamedDef;
use crate::props::PropValue;
use crate::pv::{self, PropMap};
use crate::view::Recip;
use crate::mimeview::MimeDoc;
use crate::pim;
use chrono::{DateTime, Utc};
use std::sync::Arc;
use ex_assist::{Host, MailboxInfo, calendar, meeting, organizer};
use ex_cal::{
    goid::GlobalObjectId,
    ical::ExportOptions,
    itip,
};
use ex_pim::{Attendee, AttendeeKind, Body, BodyKind, CalendarItem, Importance, Person, ResponseStatus};
use ex_store::Item;

/// What a submitted message is, as far as meetings go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Submission {
    /// `IPM.Schedule.Meeting.Request`: a new meeting or an update.
    Request,
    /// `IPM.Schedule.Meeting.Canceled`.
    Cancel,
    /// `IPM.Schedule.Meeting.Resp.Pos/Neg/Tent` (a counter proposal is a tentative one).
    Response(ResponseStatus),
}

/// A class and its
/// subclasses (`IPM.Schedule.Meeting.Request.Foo`) count.
pub(crate) fn submission_of(class: &str) -> Option<Submission> {
    let c = class.to_ascii_lowercase();
    let is = |p: &str| c == p || c.strip_prefix(p).is_some_and(|r| r.starts_with('.'));
    if is("ipm.schedule.meeting.request") {
        Some(Submission::Request)
    } else if is("ipm.schedule.meeting.canceled") {
        Some(Submission::Cancel)
    } else if is("ipm.schedule.meeting.resp.pos") {
        Some(Submission::Response(ResponseStatus::Accepted))
    } else if is("ipm.schedule.meeting.resp.neg") {
        Some(Submission::Response(ResponseStatus::Declined))
    } else if is("ipm.schedule.meeting.resp.tent") {
        Some(Submission::Response(ResponseStatus::Tentative))
    } else {
        None
    }
}

/// The saved message as `submit` sees it.
pub(crate) struct Message<'a> {
    pub subject: &'a str,
    /// Plain text body.
    pub body: Option<String>,
    /// The message document: the HTML body, sensitivity, importance and attachments.
    pub doc: Option<Arc<MimeDoc>>,
    pub recips: &'a [Recip],
    /// Stored properties (named ones included), by property id.
    pub props: &'a PropMap,
}

#[derive(Debug)]
pub(crate) enum Failure {
    /// Nothing to send to.
    NoRecipients,
    Invalid,
    Failed,
}

fn prop<'a>(env: &Env, m: &'a Message<'_>, def: &NamedDef) -> Option<&'a PropValue> {
    m.props.get(&env.named.id_of(def)?)
}

fn time(v: Option<&PropValue>) -> Option<DateTime<Utc>> {
    match v? {
        PropValue::SysTime(ft) => pv::from_filetime(*ft),
        _ => None,
    }
}

fn int(v: Option<&PropValue>) -> Option<i64> {
    match v? {
        PropValue::I32(n) => Some(i64::from(*n)),
        PropValue::I16(n) => Some(i64::from(*n)),
        PropValue::I64(n) => Some(*n),
        PropValue::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

fn flag(v: Option<&PropValue>) -> bool {
    int(v).is_some_and(|n| n != 0)
}

fn text(v: Option<&PropValue>) -> Option<String> {
    match v? {
        PropValue::Unicode(s) => Some(s.clone()),
        PropValue::Str8(b) => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    }
    .filter(|s| !s.is_empty())
}

/// `PidLidCleanGlobalObjectId` (or the series part of `PidLidGlobalObjectId`) of the message.
fn clean_goid(env: &Env, m: &Message<'_>) -> Option<GlobalObjectId> {
    for def in [&nd::LID_CLEAN_GLOBAL_OBJECT_ID, &nd::LID_GLOBAL_OBJECT_ID] {
        if let Some(PropValue::Binary(b)) = prop(env, m, def)
            && let Ok(g) = GlobalObjectId::parse(b)
        {
            return Some(g.clean());
        }
    }
    None
}

/// The attendees a recipient table stands for: To required, Cc optional, Bcc resources (Outlook's meeting
/// recipient types, MS-OXOCAL 2.2.4.9 `PidTagRecipientType`).
fn attendees(recips: &[Recip], organizer: &MailboxInfo) -> Vec<Attendee> {
    let mut out: Vec<Attendee> = Vec::new();
    for r in recips {
        if r.email.is_empty() || organizer.owns(&r.email) || out.iter().any(|a| a.email.eq_ignore_ascii_case(&r.email)) {
            continue;
        }
        let kind = match r.rtype & 0x0F {
            2 => AttendeeKind::Optional,
            3 => AttendeeKind::Resource,
            _ => AttendeeKind::Required,
        };
        out.push(Attendee { name: r.name.clone(), email: r.email.clone(), kind, response: ResponseStatus::NotResponded });
    }
    out
}

/// `PidLidReminderDelta` of a meeting request that stands for "the default reminder of the recipient".
const DEFAULT_REMINDER_MARKER: i64 = 1_525_252_321;
const MAX_REMINDER_MINUTES: i64 = 2_629_800;

/// The time zone of a `PidLidAppointmentTimeZoneDefinition*Display` value: its name, and the rules when it has no known name.
fn zone_of(v: Option<&PropValue>) -> Option<(String, Option<ex_pim::ZoneRules>)> {
    let PropValue::Binary(b) = v? else { return None };
    let rules = ex_cal::tz::wire::parse_tz_definition(b).ok()?;
    let zone = ex_cal::Zone::from_rules_matched(&rules);
    Some(if zone.iana_name().is_some() {
        (zone.windows_name().unwrap_or_else(|| zone.name()), None)
    } else {
        (if rules.name.is_empty() { "Customized Time Zone".to_owned() } else { rules.name.clone() }, Some(rules))
    })
}

/// [`item_from`] of a request or a cancellation, with everything else the message says about the meeting: recurrence,
/// time zone, reminder, show-as status, sensitivity, categories, response options and the body in its own format.
/// In cached mode Outlook submits the request before it uploads its calendar item, so the message is all there is.
// The request reaches the attendee with the properties the client wrote; MeetingRequest.CopyMeetingRequestProperties
// copies them to the calendar item (MeetingMessage.WriteOnCreateProperties: sensitivity, categories, reminder;
// CalendarItemProperties: time zone definitions, DisallowNewTimeProposal, IsResponseRequested, OwnerAppointmentID;
// UpdateFreeBusyStatus: the intended status, Busy when missing; ReloadRecurrence; Body.CopyBody).
fn meeting_from(env: &Env, m: &Message<'_>, base: Option<&CalendarItem>, mailbox: &MailboxInfo, goid: &GlobalObjectId) -> CalendarItem {
    let seed = item_from(env, m, base, mailbox, goid);
    let mut set = m.props.clone();
    // The subject and body come from the document, the sequence number and the show-as status are decided here: a
    // request carries the attendee's (tentative) status in PidLidBusyStatus.
    for id in [0x0037, 0x1000, 0x1013] {
        set.remove(&id);
    }
    for d in [&nd::LID_APPOINTMENT_SEQUENCE, &nd::LID_BUSY_STATUS] {
        if let Some(id) = env.named.id_of(d) {
            set.remove(&id);
        }
    }
    if let Some(id) = env.named.id_of(&nd::LID_REMINDER_DELTA)
        && let Some(n) = int(set.get(&id))
        && (n == DEFAULT_REMINDER_MARKER || !(0..=MAX_REMINDER_MINUTES).contains(&n))
    {
        set.insert(id, PropValue::I32(15));
    }
    let applied = pim::apply(ex_pim::CLASS_APPOINTMENT, &seed.subject, &seed.to_props(), &set, &[], &env.named);
    let mut c = CalendarItem::from_props(&applied.props);
    c.last_modified = seed.last_modified;
    if let Some(n) = int(prop(env, m, &nd::LID_INTENDED_BUSY_STATUS)).filter(|n| (0..=4).contains(n)) {
        c.busy = ex_pim::BusyStatus::from_eas(n);
    }
    // A series has its zone from the recurrence's definition.
    if c.recurrence.is_none()
        && let Some((name, rules)) = zone_of(prop(env, m, &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_START_DISPLAY))
    {
        c.end_timezone = zone_of(prop(env, m, &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_END_DISPLAY)).map(|(n, _)| n).filter(|n| *n != name);
        c.timezone = Some(name);
        c.time_zone_rules = rules;
    }
    if let Some(v) = prop(env, m, &nd::LID_APPOINTMENT_NOT_ALLOW_PROPOSE) {
        c.allow_new_time_proposal = Some(!flag(Some(v)));
    }
    if let Some(v) = m.props.get(&0x0063) {
        c.response_requested = Some(flag(Some(v)));
    }
    if let Some(n) = int(m.props.get(&0x0062)) {
        c.extra.insert("owner_appt_id".into(), n.into());
    }
    if let Some(doc) = &m.doc {
        if let Some(n) = doc.sensitivity {
            c.sensitivity = ex_pim::Sensitivity::from_eas(n.into());
        }
        if let Some(n) = doc.importance {
            c.importance = Importance::from_eas(n.into());
        }
        if let Some(h) = doc.html.as_ref().filter(|h| !h.trim().is_empty()) {
            c.body = Some(Body::html(h.clone()));
        } else if doc.text.as_ref().is_none_or(|t| t.is_empty())
            && let Some(PropValue::Binary(b)) = m.props.get(&0x1009)
            && let Some(rtf) = ex_smtp::template_body::rtf_decompress(b)
        {
            let (html, text) = ex_smtp::template_body::rtf_body(&rtf);
            c.body = Some(if html { Body::html(text) } else { Body::text(text) }).filter(|b| !b.text.trim().is_empty());
        }
    }
    c
}

/// The occurrence of the organizer's stored series a message is about: the series as the organizer's sent meeting, the
/// original start of the occurrence, and the occurrence as a meeting of its own.
// The PidLidGlobalObjectId of a message about one occurrence carries its date (GlobalObjectId.Date);
// MeetingMessageInstance.GetCorrelatedItem opens that occurrence of the series, the rest of the series stays as it is.
fn occurrence_of(env: &Env, m: &Message<'_>, stored: Option<&CalendarItem>, mailbox: &MailboxInfo) -> Option<(CalendarItem, DateTime<Utc>, CalendarItem)> {
    let Some(PropValue::Binary(b)) = prop(env, m, &nd::LID_GLOBAL_OBJECT_ID) else { return None };
    let date = GlobalObjectId::parse(b).ok()?.instance_date()?;
    let stored = stored.filter(|c| c.recurrence.is_some() && !c.is_received)?;
    // Outlook may have uploaded the series with the occurrence changed or deleted already: ask the plain pattern.
    let plain = CalendarItem { exceptions: Vec::new(), deleted_occurrences: Vec::new(), ..stored.clone() };
    let pattern = ex_cal::Series::from_item(&plain).ok()?;
    let noon = date.and_hms_opt(12, 0, 0)?.and_utc();
    let occ = pattern.occurrences_limited(noon - chrono::Duration::days(2), noon + chrono::Duration::days(2), 16).into_iter().find(|o| pattern.zone().to_local(o.original_start).date() == date)?;
    let mut series = stored.clone();
    series.deleted_occurrences.retain(|d| pattern.zone().to_local(*d).date() != date);
    series.organizer = Some(Person { name: mailbox.display_name.clone(), email: mailbox.address.clone() });
    series.is_meeting = true;
    series.meeting_request_sent = true;
    if let Some(n) = int(prop(env, m, &nd::LID_APPOINTMENT_SEQUENCE)).and_then(|n| u32::try_from(n).ok()) {
        series.sequence = series.sequence.max(n.saturating_sub(1));
    }
    let single = CalendarItem { recurrence: None, start: Some(occ.start), end: Some(occ.end), ..plain };
    Some((series, occ.original_start, single))
}

/// The subject of the meeting without the "Canceled: " Outlook puts before it (in its language: PidTagSubjectPrefix); the
/// cancellation that goes out gets the prefix again.
fn without_prefix(m: &Message<'_>, subject: &str) -> String {
    let own = text(m.props.get(&0x003D)).filter(|p| !p.trim().is_empty());
    let cut = own.as_deref().and_then(|p| subject.strip_prefix(p)).or_else(|| subject.strip_prefix("Canceled: "));
    cut.unwrap_or(subject).to_owned()
}

/// The attachments of the message, for the request that goes out.
// The request is the client's message, attachments included (MeetingRequest.ReplaceAttachments).
fn attachments_of(m: &Message<'_>) -> Vec<meeting::Attachment> {
    m.doc.iter().flat_map(|d| &d.attachments).map(|a| meeting::Attachment { name: a.name.clone(), content_type: a.content_type.clone(), content_id: a.content_id.clone(), inline: a.inline, is_message: a.is_message, data: a.data.clone() }).collect()
}

/// The attachments of the message for the organizer's calendar item; `stored` stays when they are the same files.
fn files_for(m: &Message<'_>, stored: &[ex_pim::PimAttachment]) -> Vec<ex_pim::PimAttachment> {
    let new: Vec<_> = attachments_of(m).iter().map(meeting::Attachment::to_pim).collect();
    let same = new.len() == stored.len() && new.iter().zip(stored).all(|(a, b)| a.name == b.name && a.data == b.data);
    if same { stored.to_vec() } else { new }
}

/// The meeting the message describes, laid over `base` (the calendar item the client saved, when there is one).
fn item_from(env: &Env, m: &Message<'_>, base: Option<&CalendarItem>, mailbox: &MailboxInfo, goid: &GlobalObjectId) -> CalendarItem {
    let mut c = base.cloned().unwrap_or_default();
    if c.global_object_id.is_none() {
        c.global_object_id = Some(goid.to_base64());
    }
    if c.uid.is_empty() {
        c.uid = goid.uid();
    }
    let (_, normalized) = pv::split_subject(m.subject);
    if !normalized.is_empty() {
        c.subject = normalized;
    }
    if let Some(b) = &m.body {
        c.body = Some(Body { kind: BodyKind::Text, text: b.clone() }).filter(|b| !b.text.is_empty());
    }
    if let Some(t) = time(prop(env, m, &nd::LID_APPOINTMENT_START_WHOLE)) {
        c.start = Some(t);
    }
    if let Some(t) = time(prop(env, m, &nd::LID_APPOINTMENT_END_WHOLE)) {
        c.end = Some(t);
    }
    if let Some(l) = text(prop(env, m, &nd::LID_LOCATION)).or_else(|| text(prop(env, m, &nd::LID_WHERE))) {
        c.location = l;
    }
    if let Some(v) = prop(env, m, &nd::LID_APPOINTMENT_SUB_TYPE) {
        c.all_day = flag(Some(v));
    }
    if let Some(n) = int(prop(env, m, &nd::LID_APPOINTMENT_SEQUENCE)).filter(|n| *n >= 0)
        && base.is_none()
    {
        c.sequence = n as u32;
    }
    if let Some(n) = int(m.props.get(&0x0017)) {
        c.importance = Importance::from_eas(n);
    }
    if let Some(t) = time(prop(env, m, &nd::LID_ATTENDEE_CRITICAL_CHANGE)) {
        c.attendee_critical_change = Some(t);
    }
    if let Some(t) = time(prop(env, m, &nd::LID_OWNER_CRITICAL_CHANGE)) {
        c.dtstamp = Some(t);
    }
    if let Some(t) = time(m.props.get(&0x3008)) {
        c.last_modified = Some(t);
    }
    let people = attendees(m.recips, mailbox);
    if !people.is_empty() {
        c.attendees = people;
    }
    c
}

/// The calendar item of `mailbox` for the meeting `goid`.
async fn find_entry(host: &dyn Host, mailbox: &MailboxInfo, goid: Option<&GlobalObjectId>) -> Result<(ex_store::Folder, Option<calendar::Entry>), Failure> {
    let (folder, entries) = calendar::entries(host.store(), mailbox.id).await.map_err(|_| Failure::Failed)?;
    let found = goid.and_then(|g| {
        entries.into_iter().find(|e| {
            e.cal.global_object_id.as_deref().and_then(|s| GlobalObjectId::from_base64(s).ok()).is_some_and(|o| o.same_meeting(g))
        })
    });
    Ok((folder, found))
}

fn send_error(e: ex_assist::Error) -> Failure {
    tracing::info!(error = %e, "MAPI meeting message refused");
    match e {
        ex_assist::Error::Invalid(..) | ex_assist::Error::Cal(_) => Failure::Invalid,
        _ => Failure::Failed,
    }
}

/// The result of handling a submitted meeting message: the properties to keep on the Sent Items copy.
pub(crate) struct Sent {
    pub info: meeting::MeetingInfo,
}

/// Drives the meeting flow for a submitted `IPM.Schedule.Meeting.*` message of `mailbox`. The calendar item is
/// stored before the messages go out (a resource answers within the same call).
pub(crate) async fn submit_meeting(env: &Env, host: &dyn Host, mailbox: &MailboxInfo, kind: Submission, m: &Message<'_>) -> Result<Sent, Failure> {
    if m.recips.iter().all(|r| r.email.is_empty()) {
        return Err(Failure::NoRecipients);
    }
    let acting = env.access.user;
    let goid = clean_goid(env, m);
    let (folder, entry) = find_entry(host, mailbox, goid.as_ref()).await?;
    let goid = goid.unwrap_or_else(|| GlobalObjectId::new_random(Utc::now()));
    let now = Utc::now();
    let opts = ExportOptions::new(now);
    let store = host.store();
    match kind {
        Submission::Request => {
            if let Some((series, original, single)) = occurrence_of(env, m, entry.as_ref().map(|e| &e.cal), mailbox)
                && let Some(e) = &entry
            {
                let mut edited = meeting_from(env, m, Some(&single), mailbox, &goid);
                edited.attachments = files_for(m, &single.attachments);
                // The request goes to the recipients the client chose; the series keeps its attendees and their answers.
                let mut changed = series.clone();
                changed.attendees = edited.attendees.clone();
                changed.exceptions.retain(|x| x.original_start != Some(original));
                changed.exceptions.push(series.exception_of(&edited, original));
                changed.exceptions.sort_by_key(|x| x.original_start);
                let (mut updated, mut outbox) = organizer::on_update_occurrence(mailbox, &series, changed, original, organizer::Send::OnlyToAll).map_err(send_error)?;
                if outbox.is_empty() {
                    return Err(Failure::NoRecipients);
                }
                outbox.attach(attachments_of(m));
                updated.attendees = series.attendees.clone();
                updated.attendee_details = series.attendee_details.clone();
                calendar::save(store, mailbox.id, &e.item, &updated).await.map_err(|_| Failure::Failed)?;
                outbox.send(host, mailbox, acting).await.map_err(send_error)?;
                return Ok(Sent { info: info_of(&edited, itip::meeting_type::FULL, mailbox) });
            }
            let mut edited = meeting_from(env, m, entry.as_ref().map(|e| &e.cal), mailbox, &goid);
            // The organizer's item keeps the files too: a later update from a phone or OWA sends them again.
            edited.attachments = files_for(m, &edited.attachments);
            // A meeting sent before is an update (sequence + 1, answers reset); a first send creates the
            // organizer's meeting. Everybody on the recipient table is addressed (`SendToAll`).
            // An item Outlook uploaded itself says nothing of a first send; the sequence number of the request does: it is
            // above 0 only for an update (the client's AppointmentSequenceNumber is the attendee's).
            let number = int(prop(env, m, &nd::LID_APPOINTMENT_SEQUENCE)).and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
            let (mut updated, mut outbox) = match entry.as_ref().filter(|e| e.cal.is_meeting && e.cal.meeting_request_sent) {
                Some(e) => organizer::on_update(mailbox, &e.cal, edited, organizer::Send::OnlyToAll).map_err(send_error)?,
                None if number > 0 => {
                    let before = CalendarItem {
                        organizer: Some(Person { name: mailbox.display_name.clone(), email: mailbox.address.clone() }),
                        is_meeting: true,
                        is_received: false,
                        meeting_request_sent: true,
                        my_response: Some(ResponseStatus::Organizer),
                        sequence: number - 1,
                        ..edited.clone()
                    };
                    organizer::on_update(mailbox, &before, CalendarItem { is_meeting: true, is_received: false, my_response: before.my_response, ..edited }, organizer::Send::OnlyToAll).map_err(send_error)?
                }
                None => organizer::on_create(mailbox, edited, organizer::Send::OnlyToAll).map_err(send_error)?,
            };
            outbox.attach(attachments_of(m));
            // The reminder of the request is the attendees'; the organizer's own item keeps its reminder.
            if let Some(e) = &entry {
                updated.reminder_minutes = e.cal.reminder_minutes;
            }
            if outbox.is_empty() {
                return Err(Failure::NoRecipients);
            }
            match &entry {
                Some(e) => calendar::save(store, mailbox.id, &e.item, &updated).await,
                None => calendar::create(store, mailbox.id, folder.id, &updated).await,
            }
            .map_err(|_| Failure::Failed)?;
            outbox.send(host, mailbox, acting).await.map_err(send_error)?;
            Ok(Sent { info: info_of(&updated, itip::meeting_type::REQUEST, mailbox) })
        }
        Submission::Cancel => {
            if let Some((mut series, original, single)) = occurrence_of(env, m, entry.as_ref().map(|e| &e.cal), mailbox) {
                let people = attendees(m.recips, mailbox);
                if people.is_empty() {
                    return Err(Failure::NoRecipients);
                }
                series.attendees = people;
                series.subject = without_prefix(m, &series.subject);
                // The organizer's own series is the client's write (the store does nothing on submit).
                organizer::on_delete_occurrence(host, mailbox, acting, &series, original, organizer::Send::OnlyToAll).await.map_err(send_error)?;
                return Ok(Sent { info: info_of(&single, itip::meeting_type::FULL, mailbox) });
            }
            let mut item = meeting_from(env, m, entry.as_ref().map(|e| &e.cal), mailbox, &goid);
            // The cancellation goes to the recipients the client chose, from the organizer.
            item.organizer = Some(Person { name: mailbox.display_name.clone(), email: mailbox.address.clone() });
            item.meeting_request_sent = true;
            item.is_meeting = true;
            item.is_cancelled = true;
            item.subject = without_prefix(m, &item.subject);
            if item.sequence == 0 {
                item.sequence = entry.as_ref().map_or(0, |e| e.cal.sequence);
            }
            let sent = organizer::on_delete(host, mailbox, acting, &item, organizer::Send::OnlyToAll).await.map_err(send_error)?;
            if !sent {
                return Err(Failure::NoRecipients);
            }
            Ok(Sent { info: info_of(&item, itip::meeting_type::FULL, mailbox) })
        }
        Submission::Response(status) => {
            // The attendee's answer: the organizer is the (first) recipient; the attendee's own item (the client
            // saved it with the answer) supplies the meeting.
            let target = m.recips.iter().find(|r| !r.email.is_empty()).map(Recip::person).ok_or(Failure::NoRecipients)?;
            let mut item = item_from(env, m, entry.as_ref().map(|e| &e.cal), mailbox, &goid);
            item.attendees.retain(|a| mailbox.owns(&a.email));
            // The subject of the answer ("Accepted: Planning") is not the meeting's: the reply names it after the
            // meeting of the calendar, and the message keeps the subject the client wrote.
            match entry.as_ref().filter(|e| !e.cal.subject.is_empty()) {
                Some(e) => item.subject = e.cal.subject.clone(),
                None => {
                    if let Some(rest) = ["Accepted: ", "Tentative: ", "Declined: ", "New Time Proposed: "].iter().find_map(|p| item.subject.strip_prefix(p)) {
                        item.subject = rest.to_owned();
                    }
                }
            }
            if item.organizer.as_ref().is_none_or(|o| o.email.is_empty()) {
                item.organizer = Some(Person { name: target.name.clone(), email: target.email.clone() });
            }
            item.is_received = true;
            // Outlook writes the comment as HTML: the message keeps it, and the reply's COMMENT is its text.
            let html = m.doc.as_ref().and_then(|d| d.html.clone());
            let text = m.body.clone().filter(|b| !b.trim().is_empty()).or_else(|| html.as_deref().map(|h| crate::view::strip_html(h).trim().to_owned()));
            let text = text.filter(|t| !t.is_empty());
            let html = html.filter(|_| text.is_some());
            let comment = text.as_deref();
            let counter = flag(prop(env, m, &nd::LID_APPOINTMENT_COUNTER_PROPOSAL));
            let reply = if counter {
                let (Some(s), Some(e)) = (time(prop(env, m, &nd::LID_APPOINTMENT_PROPOSED_START_WHOLE)), time(prop(env, m, &nd::LID_APPOINTMENT_PROPOSED_END_WHOLE))) else {
                    return Err(Failure::Invalid);
                };
                // The proposal is made on the meeting as the organizer sent it.
                Some(itip::counter(&item, &mailbox.address, status, s, e, comment, &opts).map_err(|_| Failure::Invalid)?)
            } else {
                itip::respond(&item, &mailbox.address, status, comment, &opts).map_err(|_| Failure::Invalid)?.reply
            };
            let Some(mut reply) = reply else { return Err(Failure::NoRecipients) };
            if !m.subject.is_empty() {
                reply.subject = m.subject.to_owned();
            }
            let raw = meeting::compose(&reply, &mailbox.display_name, now, host.hostname(), comment.map(str::to_owned), html).map_err(|_| Failure::Failed)?;
            host.send(acting, raw, reply.to.clone()).await.map_err(|e| {
                tracing::info!(error = %e, "MAPI meeting response refused");
                Failure::Failed
            })?;
            let mut info = meeting::MeetingInfo::from_props(&reply.props);
            info.calendar_processed = true;
            info.organizer = reply.to.first().cloned().unwrap_or_default();
            Ok(Sent { info })
        }
    }
}

fn info_of(c: &CalendarItem, mtype: u32, mailbox: &MailboxInfo) -> meeting::MeetingInfo {
    let goid = c.global_object_id.as_deref().and_then(|g| GlobalObjectId::from_base64(g).ok());
    let mut i = meeting::MeetingInfo {
        global_object_id: c.global_object_id.clone().unwrap_or_default(),
        clean_global_object_id: goid.map(|g| g.clean().to_base64()).unwrap_or_default(),
        meeting_type: mtype,
        start_whole: c.start,
        end_whole: c.end,
        location: c.location.clone(),
        is_recurring: c.recurrence.is_some(),
        is_all_day: c.all_day,
        appointment_sequence: c.sequence,
        appointment_sequence_time: c.dtstamp,
        calendar_processed: true,
        organizer: mailbox.address.clone(),
        response_requested: true,
        importance: c.importance,
        ..Default::default()
    };
    i.counter_proposal = false;
    i
}

/// A calendar item submitted with attendees (Outlook sends the meeting from the calendar item): the organizer's
/// create or update. `before` is the item as stored before the client's save. Returns the item to store and the
/// messages; the caller stores first and sends then.
pub(crate) fn submit_appointment(mailbox: &MailboxInfo, before: Option<&CalendarItem>, saved: CalendarItem, recips: &[Recip]) -> Result<(CalendarItem, organizer::Outbox), Failure> {
    let mut edited = saved;
    let mut people = attendees(recips, mailbox);
    if people.is_empty() {
        return Err(Failure::NoRecipients);
    }
    // Responses already recorded for the same people stay (an update must not reset them).
    if let Some(old) = before {
        for p in &mut people {
            if let Some(o) = old.attendees.iter().find(|o| o.email.eq_ignore_ascii_case(&p.email)) {
                p.response = o.response;
            }
        }
    }
    edited.attendees = people;
    match before.filter(|b| b.is_meeting && b.meeting_request_sent) {
        Some(old) => organizer::on_update(mailbox, old, edited, organizer::Send::OnlyToAll).map_err(send_error),
        None => organizer::on_create(mailbox, edited, organizer::Send::OnlyToAll).map_err(send_error),
    }
}

/// The calendar item of a stored PIM item; `modified` is the item's PidTagLastModificationTime.
pub(crate) fn calendar_of(item: &Item, modified: Option<DateTime<Utc>>) -> CalendarItem {
    let mut c = CalendarItem::from_props(&item.props);
    c.last_modified = modified;
    c
}
