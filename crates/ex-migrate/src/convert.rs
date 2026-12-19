//! EWS item elements -> typed values (`ex-pim` model, message flags). Pure functions, no I/O.

use crate::{
    source::{ext_prop, parse_dt},
    xml::Node,
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::{DateTime, NaiveDate, Utc};
use ex_cal::Zone;
use ex_pim::{
    Attendee, AttendeeKind, Body, BusyStatus, CalendarException, CalendarItem, Contact, Importance, Note, Person, PostalAddress, Recurrence,
    RecurrencePattern, RecurrenceRange, ResponseStatus, Sensitivity, Task, Weekday,
};
use ex_store::Flags;
use serde_json::{Value, json};
use std::collections::HashMap;

// ------------------------------------------------------------------ common

pub fn categories_of(n: &Node) -> Vec<String> {
    n.c("Categories").map(|c| c.all("String").map(|s| s.trimmed().to_owned()).filter(|s| !s.is_empty()).collect()).unwrap_or_default()
}

pub fn body_of(n: &Node) -> Option<Body> {
    let b = n.c("Body")?;
    if b.text.trim().is_empty() {
        return None;
    }
    Some(if b.attr("BodyType").is_some_and(|t| t.eq_ignore_ascii_case("HTML")) { Body::html(b.text.clone()) } else { Body::text(b.text.clone()) })
}

fn dt(n: &Node, name: &str) -> Option<DateTime<Utc>> {
    n.text_of(name).and_then(parse_dt)
}

/// Date part of an `xs:date` (with or without zone) as midnight UTC.
pub fn date_of(s: &str) -> Option<DateTime<Utc>> {
    let d = NaiveDate::parse_from_str(s.trim().get(..10)?, "%Y-%m-%d").ok()?;
    Some(d.and_hms_opt(0, 0, 0)?.and_utc())
}

/// A file or item attachment listed on an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRef {
    pub id: String,
    pub name: String,
    pub content_type: String,
    pub content_id: Option<String>,
    pub size: u64,
    pub inline: bool,
    pub is_contact_photo: bool,
    /// `FileAttachment`, `ItemAttachment` or `ReferenceAttachment`.
    pub kind: String,
}

pub fn attachments_of(n: &Node) -> Vec<AttachmentRef> {
    let Some(a) = n.c("Attachments") else { return Vec::new() };
    a.children
        .iter()
        .map(|x| AttachmentRef {
            id: x.c("AttachmentId").and_then(|i| i.attr("Id")).unwrap_or_default().to_owned(),
            name: x.text_of("Name").unwrap_or("attachment").to_owned(),
            content_type: x.text_of("ContentType").unwrap_or("application/octet-stream").to_owned(),
            content_id: x.text_of("ContentId").map(str::to_owned),
            size: x.int_of("Size").unwrap_or(0).max(0) as u64,
            inline: x.bool_of("IsInline").unwrap_or(false),
            is_contact_photo: x.bool_of("IsContactPhoto").unwrap_or(false),
            kind: x.name.clone(),
        })
        .filter(|a| !a.id.is_empty())
        .collect()
}

/// Turns a `GetAttachment` result into inline attachment data. Item attachments become `message/rfc822`.
pub fn attachment_data(r: &AttachmentRef, n: &Node) -> Result<ex_pim::PimAttachment, String> {
    let (data, content_type, name) = match n.name.as_str() {
        "FileAttachment" => {
            let c = n.c("Content").ok_or("attachment has no content")?;
            let raw = B64.decode(c.trimmed().as_bytes()).map_err(|e| format!("bad base64: {e}"))?;
            (raw, r.content_type.clone(), r.name.clone())
        }
        "ItemAttachment" => {
            let m = n.find("MimeContent").ok_or("item attachment without MIME content")?;
            let raw = B64.decode(m.trimmed().as_bytes()).map_err(|e| format!("bad base64: {e}"))?;
            let name = if r.name.to_ascii_lowercase().ends_with(".eml") { r.name.clone() } else { format!("{}.eml", r.name) };
            (raw, "message/rfc822".to_owned(), name)
        }
        other => return Err(format!("{other} cannot be copied")),
    };
    Ok(ex_pim::PimAttachment { name, content_type, content_id: r.content_id.clone(), inline: r.inline, size: data.len() as u64, data: B64.encode(&data), ..Default::default() })
}

// ------------------------------------------------------------------ mail

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlagStatus {
    #[default]
    NotFlagged,
    Flagged,
    Complete,
}

/// The EWS `Flag` element of a message: the status and the follow-up dates. Exchange renders `StartDate` /
/// `DueDate` for a flagged item and `CompleteDate` for a completed one (`FlagProperty.GetFlag` reads
/// `TaskSchema.StartDate` / `TaskSchema.DueDate` / `ItemSchema.CompleteDate`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MailFlag {
    pub status: FlagStatus,
    pub start: Option<DateTime<Utc>>,
    pub due: Option<DateTime<Utc>>,
    pub complete: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct MailData {
    pub class: String,
    pub mime: Vec<u8>,
    pub is_read: bool,
    pub flag: MailFlag,
    pub is_draft: bool,
    pub categories: Vec<String>,
    pub received: Option<DateTime<Utc>>,
    pub sent: Option<DateTime<Utc>>,
    pub importance: Importance,
    /// `PidTagLastVerbExecuted`: 102 reply, 103 reply all, 104 forward.
    pub last_verb: Option<i64>,
    pub subject: String,
    /// `ReminderIsSet` / `ReminderDueBy` / `ReminderMinutesBeforeStart`: the reminder of a message
    /// (`InternalSchema.ReminderIsSetInternal` = `PidLidReminderSet`, `ReminderDueByInternal` = `PidLidReminderTime`,
    /// `ReminderMinutesBeforeStartInternal` = `PidLidReminderDelta`).
    pub reminder_set: bool,
    pub reminder_due: Option<DateTime<Utc>>,
    pub reminder_minutes: Option<u32>,
}

/// Revision of the mail conversion: 2 keeps the class of posts (`IPM.Post`) and documents (`IPM.Document.*`) too; 1 kept the
/// source's message class for reports, meeting messages and S/MIME; revision 0 stored every message as `IPM.Note`.
pub const MAIL_REV: i64 = 2;

/// The message class the target item gets: the source's, when it is a plausible class name, else `IPM.Note`.
pub fn target_class(class: &str) -> &str {
    // The families of messages Exchange stores in mail folders: notes (incl. S/MIME, voice mail), meeting messages, reports,
    // posts (`IPM.Post`) and documents (`IPM.Document.*`, a file stored as a message). All of them carry their MIME and
    // attachments like a note. `IPM.Activity` (a journal entry) is not a message: it is copied as a property item with its log fields (`parse_journal`).
    let c = class.trim();
    let l = c.to_ascii_lowercase();
    let message = l.starts_with("ipm.note")
        || l.starts_with("ipm.schedule.meeting")
        || l.starts_with("report.")
        || l == "ipm.post"
        || l.starts_with("ipm.post.")
        || l.starts_with("ipm.document.");
    if message && c.len() <= 255 && c.bytes().all(|b| b.is_ascii_graphic()) { c } else { "IPM.Note" }
}

pub fn parse_flag(n: &Node) -> MailFlag {
    let f = n.c("Flag");
    let date = |name: &str| f.and_then(|f| f.text_of(name)).and_then(parse_dt);
    MailFlag {
        status: match f.and_then(|f| f.text_of("FlagStatus")) {
            Some("Flagged") => FlagStatus::Flagged,
            Some("Complete") => FlagStatus::Complete,
            _ => FlagStatus::NotFlagged,
        },
        start: date("StartDate"),
        due: date("DueDate"),
        complete: date("CompleteDate"),
    }
}

pub fn parse_mail(n: &Node) -> Result<MailData, String> {
    let mime = match n.c("MimeContent") {
        Some(m) => B64.decode(m.trimmed().as_bytes()).map_err(|e| format!("bad MIME base64: {e}"))?,
        None => return Err("item has no MIME content".into()),
    };
    if mime.is_empty() {
        return Err("item has empty MIME content".into());
    }
    let reminder_set = n.bool_of("ReminderIsSet").unwrap_or(false);
    Ok(MailData {
        class: n.text_of("ItemClass").unwrap_or("IPM.Note").to_owned(),
        mime,
        is_read: n.bool_of("IsRead").unwrap_or(false),
        flag: parse_flag(n),
        is_draft: n.bool_of("IsDraft").unwrap_or(false),
        categories: categories_of(n),
        received: dt(n, "DateTimeReceived"),
        sent: dt(n, "DateTimeSent"),
        importance: n.text_of("Importance").and_then(Importance::from_ews).unwrap_or_default(),
        last_verb: ext_prop(n, "0x1081").and_then(|v| v.parse().ok()),
        subject: n.text_of("Subject").unwrap_or_default().to_owned(),
        reminder_set,
        reminder_due: if reminder_set { dt(n, "ReminderDueBy") } else { None },
        reminder_minutes: if reminder_set { n.int_of("ReminderMinutesBeforeStart").and_then(|v| u32::try_from(v).ok()) } else { None },
    })
}

pub fn mail_flags(m: &MailData) -> Flags {
    let mut f = Flags(0);
    if m.is_read {
        f = f.with(Flags::SEEN);
    }
    if m.flag.status == FlagStatus::Flagged {
        f = f.with(Flags::FLAGGED);
    } else if m.flag.status == FlagStatus::Complete {
        // `FlagStatus.Complete`: not `\Flagged` (IMAP4), kept as its own state.
        f = f.with(Flags::FLAG_COMPLETE);
    }
    if m.is_draft {
        f = f.with(Flags::DRAFT);
    }
    match m.last_verb {
        Some(102 | 103) => f = f.with(Flags::ANSWERED),
        Some(104) => f = f.with(Flags::FORWARDED),
        _ => {}
    }
    f
}

// ------------------------------------------------------------------ calendar

/// Addresses needed to turn legacy DNs (`RoutingType` EX) into SMTP.
#[derive(Debug, Clone, Default)]
pub struct ConvertCtx {
    /// SMTP addresses of the mailbox being migrated (lower case).
    pub own_addresses: Vec<String>,
    /// Legacy DN (lower case) -> SMTP address.
    pub resolved: HashMap<String, String>,
}

impl ConvertCtx {
    fn is_own(&self, email: &str) -> bool {
        self.own_addresses.iter().any(|a| a.eq_ignore_ascii_case(email))
    }
    fn mailbox(&self, m: &Node) -> Person {
        let routing = m.text_of("RoutingType").unwrap_or("SMTP");
        let mut email = m.text_of("EmailAddress").unwrap_or_default().to_owned();
        if routing.eq_ignore_ascii_case("EX")
            && let Some(s) = self.resolved.get(&email.to_ascii_lowercase())
        {
            email = s.clone();
        }
        Person { name: m.text_of("Name").unwrap_or_default().to_owned(), email }
    }
}

/// Legacy DNs of the people in a calendar item (to resolve before converting).
pub fn legacy_addresses(n: &Node) -> Vec<String> {
    let mut boxes = Vec::new();
    n.find_all("Mailbox", &mut boxes);
    let mut out: Vec<String> = boxes
        .into_iter()
        .filter(|m| m.text_of("RoutingType").is_some_and(|r| r.eq_ignore_ascii_case("EX")))
        .filter_map(|m| m.text_of("EmailAddress").map(str::to_owned))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn attendees(n: &Node, ctx: &ConvertCtx) -> Vec<Attendee> {
    let mut out = Vec::new();
    for (el, kind) in [("RequiredAttendees", AttendeeKind::Required), ("OptionalAttendees", AttendeeKind::Optional), ("Resources", AttendeeKind::Resource)] {
        let Some(list) = n.c(el) else { continue };
        for a in list.all("Attendee") {
            let Some(mb) = a.c("Mailbox") else { continue };
            let p = ctx.mailbox(mb);
            if p.email.is_empty() {
                continue;
            }
            out.push(Attendee { name: p.name, email: p.email, kind, response: a.text_of("ResponseType").map(ResponseStatus::from_ews).unwrap_or_default() });
        }
    }
    out
}

fn days_of(text: &str) -> Vec<Weekday> {
    let mut out = Vec::new();
    for w in text.split_whitespace() {
        match w {
            "Day" => out.extend(ex_pim::ALL_DAYS),
            "Weekday" => out.extend(ex_pim::WEEKDAYS),
            "WeekendDay" => out.extend(ex_pim::WEEKEND_DAYS),
            other => out.extend(Weekday::parse(other)),
        }
    }
    out.sort();
    out.dedup();
    out
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const INDEXES: [&str; 5] = ["First", "Second", "Third", "Fourth", "Last"];

fn month_no(s: Option<&str>) -> u8 {
    MONTHS.iter().position(|m| Some(*m) == s).map_or(1, |p| p as u8 + 1)
}
fn week_index(s: Option<&str>) -> u8 {
    INDEXES.iter().position(|m| Some(*m) == s).map_or(1, |p| p as u8 + 1)
}

/// An EWS `Recurrence` element. Returns the model and whether it is a task "regenerating" pattern.
/// `anchor` (the series start) supplies the weekday / day of month regenerating patterns lack.
pub fn recurrence_of(n: &Node, anchor: Option<DateTime<Utc>>) -> Option<(Recurrence, bool)> {
    use chrono::{Datelike, Weekday as CW};
    let mut pattern = None;
    let mut interval = 1u32;
    let mut first_day = None;
    let mut range = RecurrenceRange::NoEnd;
    let mut regenerate = false;
    let int = |c: &Node, name: &str| c.int_of(name).and_then(|v| u32::try_from(v).ok());
    for c in &n.children {
        match c.name.as_str() {
            "DailyRecurrence" | "DailyRegeneration" => {
                regenerate |= c.name == "DailyRegeneration";
                pattern = Some(RecurrencePattern::Daily);
                interval = int(c, "Interval").unwrap_or(1);
            }
            "WeeklyRecurrence" => {
                pattern = Some(RecurrencePattern::Weekly { days: days_of(c.text_of("DaysOfWeek").unwrap_or_default()) });
                interval = int(c, "Interval").unwrap_or(1);
                first_day = c.text_of("FirstDayOfWeek").and_then(Weekday::parse);
            }
            "WeeklyRegeneration" => {
                regenerate = true;
                let day = match anchor.map(|a| a.weekday()) {
                    Some(CW::Mon) => Weekday::Monday,
                    Some(CW::Tue) => Weekday::Tuesday,
                    Some(CW::Wed) => Weekday::Wednesday,
                    Some(CW::Thu) => Weekday::Thursday,
                    Some(CW::Fri) => Weekday::Friday,
                    Some(CW::Sat) => Weekday::Saturday,
                    _ => Weekday::Sunday,
                };
                pattern = Some(RecurrencePattern::Weekly { days: vec![day] });
                interval = int(c, "Interval").unwrap_or(1);
            }
            "AbsoluteMonthlyRecurrence" | "MonthlyRegeneration" => {
                regenerate |= c.name == "MonthlyRegeneration";
                let day = int(c, "DayOfMonth").or_else(|| anchor.map(|a| a.day())).unwrap_or(1).clamp(1, 31) as u8;
                pattern = Some(RecurrencePattern::MonthlyByDate { day });
                interval = int(c, "Interval").unwrap_or(1);
            }
            "RelativeMonthlyRecurrence" => {
                pattern = Some(RecurrencePattern::MonthlyByWeekday { week: week_index(c.text_of("DayOfWeekIndex")), days: days_of(c.text_of("DaysOfWeek").unwrap_or_default()) });
                interval = int(c, "Interval").unwrap_or(1);
            }
            "AbsoluteYearlyRecurrence" => {
                pattern = Some(RecurrencePattern::YearlyByDate { month: month_no(c.text_of("Month")), day: int(c, "DayOfMonth").unwrap_or(1).clamp(1, 31) as u8 });
            }
            "YearlyRegeneration" => {
                regenerate = true;
                pattern = Some(RecurrencePattern::YearlyByDate { month: anchor.map_or(1, |a| a.month() as u8), day: anchor.map_or(1, |a| a.day() as u8) });
                interval = int(c, "Interval").unwrap_or(1);
            }
            "RelativeYearlyRecurrence" => {
                pattern = Some(RecurrencePattern::YearlyByWeekday {
                    month: month_no(c.text_of("Month")),
                    week: week_index(c.text_of("DayOfWeekIndex")),
                    days: days_of(c.text_of("DaysOfWeek").unwrap_or_default()),
                });
            }
            "EndDateRecurrence" => {
                if let Some(d) = c.text_of("EndDate").and_then(date_of) {
                    range = RecurrenceRange::Until { date: d };
                }
            }
            "NumberedRecurrence" => {
                if let Some(count) = int(c, "NumberOfOccurrences") {
                    range = RecurrenceRange::Count { occurrences: count };
                }
            }
            _ => {}
        }
    }
    Some((Recurrence { pattern: pattern?, interval: interval.clamp(1, 999), range, first_day_of_week: first_day }, regenerate))
}

/// A modified occurrence listed on the master: the id of the occurrence item and the original start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OccurrenceRef {
    pub id: String,
    pub original_start: Option<DateTime<Utc>>,
}

/// A time zone as the source names it: the `Id` and `Name` attributes of `StartTimeZone` / `EndTimeZone`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SrcZone {
    pub id: Option<String>,
    pub name: Option<String>,
}

impl SrcZone {
    fn of(n: &Node, element: &str) -> SrcZone {
        let z = n.c(element);
        let attr = |a: &str| z.and_then(|z| z.attr(a)).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        SrcZone { id: attr("Id"), name: attr("Name") }
    }
}

#[derive(Debug, Clone)]
pub struct CalendarParsed {
    pub item: CalendarItem,
    pub modified: Vec<OccurrenceRef>,
    pub attachments: Vec<AttachmentRef>,
    /// `CalendarItemType`: `Single`, `RecurringMaster`, `Exception`, `Occurrence`.
    pub item_type: String,
    /// `StartTimeZone` / `EndTimeZone` as the source sent them (`item.timezone` holds the unchecked start id until
    /// [`finish_calendar`] ran).
    pub start_zone: SrcZone,
    pub end_zone: SrcZone,
    /// Why the item has no usable start or end time (nothing from the source, or text that is no date and time).
    pub time_defect: Option<String>,
}

/// What `Start` / `End` of the item element hold, or why it cannot be used.
fn time_defect(n: &Node) -> Option<String> {
    for (name, required) in [("Start", true), ("End", false)] {
        match n.text_of(name).map(str::trim).filter(|t| !t.is_empty()) {
            None if required => return Some(format!("the source returned no {name} time")),
            None => {}
            Some(t) if parse_dt(t).is_none() => return Some(format!("{name} \"{t}\" is not a date and time")),
            Some(_) => {}
        }
    }
    None
}

fn hex_upper(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

pub fn parse_calendar(n: &Node, ctx: &ConvertCtx) -> CalendarParsed {
    let mut c = CalendarItem {
        subject: n.text_of("Subject").unwrap_or_default().to_owned(),
        start: dt(n, "Start"),
        end: dt(n, "End"),
        all_day: n.bool_of("IsAllDayEvent").unwrap_or(false),
        location: n.text_of("Location").unwrap_or_default().to_owned(),
        body: body_of(n),
        organizer: n.c("Organizer").and_then(|o| o.c("Mailbox")).map(|m| ctx.mailbox(m)).filter(|p| !p.email.is_empty() || !p.name.is_empty()),
        attendees: attendees(n, ctx),
        busy: n.text_of("LegacyFreeBusyStatus").and_then(BusyStatus::from_ews).unwrap_or_default(),
        sensitivity: n.text_of("Sensitivity").and_then(Sensitivity::from_ews).unwrap_or_default(),
        timezone: n.c("StartTimeZone").and_then(|z| z.attr("Id")).map(str::to_owned).filter(|s| !s.is_empty()),
        end_timezone: None,
        categories: categories_of(n),
        dtstamp: dt(n, "DateTimeStamp").or_else(|| dt(n, "DateTimeSent")),
        is_meeting: n.bool_of("IsMeeting").unwrap_or(false),
        // AppointmentState bit 4 is the cancelled flag (bit 1 meeting, bit 2 received, bit 8 forward).
        is_cancelled: n.bool_of("IsCancelled").unwrap_or_else(|| n.int_of("AppointmentState").is_some_and(|s| s & 4 != 0)),
        meeting_request_sent: n.bool_of("MeetingRequestWasSent").unwrap_or(false),
        response_requested: n.bool_of("IsResponseRequested"),
        my_response: n.text_of("MyResponseType").map(ResponseStatus::from_ews),
        sequence: n.int_of("AppointmentSequenceNumber").and_then(|v| u32::try_from(v).ok()).unwrap_or(0),
        allow_new_time_proposal: n.bool_of("AllowNewTimeProposal"),
        ..Default::default()
    };
    c.reminder_minutes = if n.bool_of("ReminderIsSet").unwrap_or(false) { n.int_of("ReminderMinutesBeforeStart").and_then(|v| u32::try_from(v).ok()) } else { None };
    if c.timezone.is_none() {
        c.timezone = n.c("MeetingTimeZone").and_then(|z| z.attr("TimeZoneName")).map(str::to_owned).filter(|s| !s.is_empty());
    }
    // AppointmentState bit 2: the item was received (somebody else organises it).
    c.is_received = match n.int_of("AppointmentState") {
        Some(s) => s & 2 != 0,
        None => c.is_meeting && c.organizer.as_ref().is_some_and(|o| !o.email.is_empty() && !ctx.is_own(&o.email)),
    };
    if c.my_response.is_none() && c.is_meeting && !c.is_received {
        c.my_response = Some(ResponseStatus::Organizer);
    }
    let item_type = n.text_of("CalendarItemType").unwrap_or("Single").to_owned();
    if let Some(r) = n.c("Recurrence") {
        c.recurrence = recurrence_of(r, c.start).map(|(r, _)| r);
    }
    // PidLidGlobalObjectId / PidLidCleanGlobalObjectId, and the UID (derived from the clean id when absent, like Exchange).
    let gobj = ext_prop(n, "meeting:3").filter(|v| !v.is_empty()).map(str::to_owned);
    let clean = ext_prop(n, "meeting:35").and_then(|v| B64.decode(v.as_bytes()).ok());
    c.uid = n.text_of("UID").map(str::to_owned).or_else(|| clean.as_deref().map(hex_upper)).unwrap_or_default();
    c.global_object_id = gobj;
    for d in n.c("DeletedOccurrences").map(|d| d.all("DeletedOccurrence").filter_map(|o| dt(o, "Start")).collect::<Vec<_>>()).unwrap_or_default() {
        c.deleted_occurrences.push(d);
    }
    let modified = n
        .c("ModifiedOccurrences")
        .map(|m| {
            m.all("Occurrence")
                .filter_map(|o| {
                    let id = o.c("ItemId")?.attr("Id")?.to_owned();
                    Some(OccurrenceRef { id, original_start: dt(o, "OriginalStart") })
                })
                .collect()
        })
        .unwrap_or_default();
    CalendarParsed {
        item: c,
        modified,
        attachments: attachments_of(n),
        item_type,
        start_zone: SrcZone::of(n, "StartTimeZone"),
        end_zone: SrcZone::of(n, "EndTimeZone"),
        time_defect: time_defect(n),
    }
}

/// Revision of the calendar conversion. Recorded with every calendar item written (`ItemRow::conv_rev`); items written
/// by an older revision are fetched again and rewritten once (`Run::repair_calendar`). Revision 1 is what the versions
/// before revisions wrote (recorded as 0).
/// 2: the time zone is normalised and an all-day item gets the zone it is local midnight in ([`finish_calendar`]).
pub const CALENDAR_REV: i64 = 2;

/// The zone a source names, as `(value to store, zone)`. The UTC zone Exchange reports for an item without a stored
/// definition (`tzone://Microsoft/Utc`) becomes `UTC`; ids no zone database knows (custom definitions) give `None`.
// An item without `TimeZoneDefinitionStart` is in `ExTimeZone.UtcTimeZone`, which
// `TimeZoneDefinitionType` renders as `tzone://Microsoft/Utc`.
pub fn resolve_src_zone(z: &SrcZone) -> Option<(String, Zone)> {
    for cand in [z.id.as_deref(), z.name.as_deref()].into_iter().flatten() {
        let lower = cand.to_ascii_lowercase();
        if lower.starts_with("tzone://microsoft/") {
            if lower.ends_with("/utc") {
                return Some(("UTC".to_owned(), Zone::utc()));
            }
            continue;
        }
        if let Some(zone) = Zone::resolve(cand) {
            return Some((cand.to_owned(), zone));
        }
    }
    // `(UTC-08:00) Pacific Time (US & Canada)`: the display name of a Windows zone.
    for cand in [z.name.as_deref(), z.id.as_deref()].into_iter().flatten() {
        if let Some(w) = ex_cal::tz::windows::windows_names().into_iter().find(|w| ex_cal::mapi_recur::zone_display_name(w).is_some_and(|d| d.eq_ignore_ascii_case(cand)))
            && let Some(zone) = Zone::resolve(w)
        {
            return Some((w.to_owned(), zone));
        }
    }
    None
}

/// The zone of the mailbox owner (`OWA.UserOptions` `timezone`), as `(value to store, zone)`.
pub fn mailbox_zone(name: &str) -> Option<(String, Zone)> {
    let name = name.trim();
    Zone::resolve(name).map(|z| (name.to_owned(), z))
}

fn local_midnight(zone: &Zone, t: DateTime<Utc>) -> bool {
    zone.to_local(t).time() == chrono::NaiveTime::MIN
}

/// Gives the item the time zone its readers need, once the source's answer is parsed.
///
/// A timed item keeps its instants; its zone is the one the source named (normalised). An all-day item must be local
/// midnight in the zone it stores: every reader (`ex_cal::series::all_day_date`, OWA's calendar view, EWS, EAS, MAPI,
/// iCalendar) takes its days from that. Exchange evaluates `IsAllDayEvent` the same way
/// (`IsAllDayEventProperty.CalculateIsAllDayEvent`: start and end are the start of a day in the item's time zone, the end
/// after the start), and for an item without a stored definition the zone it assumes is UTC
/// (`StartTimeZoneProperty`), where the mailbox's own zone is the one the flag was evaluated in over EWS. So the zone is, in
/// this order, the item's own non-UTC zone, the mailbox owner's zone, UTC: the first one in which start and end are local
/// midnights. Where none is, the item is stored as the source sent it and a warning names it.
pub fn finish_calendar(p: &mut CalendarParsed, mailbox: Option<&(String, Zone)>) -> Vec<String> {
    let mut warnings = Vec::new();
    let c = &mut p.item;
    let start_zone = resolve_src_zone(&p.start_zone).or_else(|| c.timezone.as_deref().and_then(|id| resolve_src_zone(&SrcZone { id: Some(id.to_owned()), name: None })));
    c.timezone = start_zone.as_ref().map(|(id, _)| id.clone());
    c.end_timezone = None;
    if !c.all_day {
        if let (Some((sid, _)), Some((eid, _))) = (&start_zone, resolve_src_zone(&p.end_zone))
            && *sid != eid
        {
            c.end_timezone = Some(eid);
        }
        return warnings;
    }
    let mut cands: Vec<(String, Zone)> = Vec::new();
    if let Some(z) = start_zone.as_ref().filter(|(_, z)| !z.is_utc()) {
        cands.push(z.clone());
    }
    if let Some(m) = mailbox.filter(|(_, z)| !z.is_utc()) {
        cands.push(m.clone());
    }
    cands.push(("UTC".to_owned(), Zone::utc()));
    let fits = |z: &Zone| match (c.start, c.end) {
        (Some(s), Some(e)) => local_midnight(z, s) && local_midnight(z, e) && e > s,
        (Some(s), None) => local_midnight(z, s),
        _ => false,
    };
    match cands.iter().find(|(_, z)| fits(z)) {
        // UTC midnights are what a zone-less item already means: keep whatever the source said.
        Some((_, z)) if z.is_utc() => {}
        Some((id, _)) => c.timezone = Some(id.clone()),
        None => warnings.push(format!("all-day item \"{}\": start and end are not midnights in its time zone nor in the mailbox's; stored as the source sent it", c.subject)),
    }
    warnings
}


/// What an exception shares with its series is not repeated in it (what an edit of one occurrence in exmail stores, see
/// `CalendarItem::exception_of`): categories, body, an attendee list that equals the series', and attachments that the
/// series has too.
pub fn trim_exceptions(c: &mut CalendarItem) {
    let (cats, body, attendees, attachments) = (c.categories.clone(), c.body.clone(), c.attendees.clone(), c.attachments.clone());
    for e in &mut c.exceptions {
        if e.categories == cats {
            e.categories.clear();
        }
        if e.body == body {
            e.body = None;
        }
        if e.attendees == attendees {
            e.attendees.clear();
        }
        if e.attachments == attachments {
            e.attachments.clear();
        }
    }
}

/// A modified occurrence (fetched by its own id) as an exception of the master.
pub fn parse_exception(n: &Node, listed: &OccurrenceRef, ctx: &ConvertCtx) -> CalendarException {
    let p = parse_calendar(n, ctx).item;
    CalendarException {
        original_start: dt(n, "OriginalStart").or(listed.original_start),
        start: p.start,
        end: p.end,
        all_day: p.all_day,
        subject: p.subject,
        location: p.location,
        body: p.body,
        busy: p.busy,
        sensitivity: p.sensitivity,
        reminder_minutes: p.reminder_minutes,
        categories: p.categories,
        attendees: p.attendees,
        ..Default::default()
    }
}

// ------------------------------------------------------------------ contacts

fn entries(n: &Node, name: &str) -> std::collections::BTreeMap<String, String> {
    n.c(name)
        .map(|e| e.all("Entry").filter_map(|x| Some((x.attr("Key")?.to_owned(), x.trimmed().to_owned()))).filter(|(_, v)| !v.is_empty()).collect())
        .unwrap_or_default()
}

pub fn parse_contact(n: &Node) -> (Contact, Vec<AttachmentRef>) {
    let s = |name: &str| n.text_of(name).unwrap_or_default().to_owned();
    let complete = n.c("CompleteName");
    let mut c = Contact {
        file_as: s("FileAs"),
        display_name: s("DisplayName"),
        given_name: s("GivenName"),
        middle_name: s("MiddleName"),
        surname: s("Surname"),
        prefix: complete.and_then(|c| c.text_of("Title")).unwrap_or_default().to_owned(),
        suffix: s("Generation"),
        nickname: s("Nickname"),
        initials: s("Initials"),
        company_name: s("CompanyName"),
        department: s("Department"),
        job_title: s("JobTitle"),
        office_location: s("OfficeLocation"),
        profession: s("Profession"),
        manager: s("Manager"),
        assistant_name: s("AssistantName"),
        spouse_name: s("SpouseName"),
        web_page: s("BusinessHomePage"),
        birthday: dt(n, "BirthdayLocal").or_else(|| dt(n, "Birthday")),
        anniversary: dt(n, "WeddingAnniversaryLocal").or_else(|| dt(n, "WeddingAnniversary")),
        emails: entries(n, "EmailAddresses"),
        phones: entries(n, "PhoneNumbers"),
        im: entries(n, "ImAddresses"),
        children: n.c("Children").map(|c| c.all("String").map(|s| s.trimmed().to_owned()).collect()).unwrap_or_default(),
        categories: categories_of(n),
        body: body_of(n),
        ..Default::default()
    };
    if let Some(pa) = n.c("PhysicalAddresses") {
        for e in pa.all("Entry") {
            let Some(key) = e.attr("Key") else { continue };
            let g = |f: &str| e.text_of(f).unwrap_or_default().to_owned();
            let a = PostalAddress { street: g("Street"), city: g("City"), state: g("State"), postal_code: g("PostalCode"), country: g("CountryOrRegion") };
            if !a.is_empty() {
                c.addresses.insert(key.to_owned(), a);
            }
        }
    }
    (c, attachments_of(n))
}

/// Subject of the store row for a contact.
pub fn contact_subject(c: &Contact, fallback: &str) -> String {
    let d = c.display();
    if d.is_empty() { fallback.to_owned() } else { d }
}

/// One member of a private distribution list (EWS `Member`/`Mailbox`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DlMember {
    pub name: String,
    /// SMTP address (a legacy DN the source's address book resolved is replaced by it); the legacy DN itself when it did not resolve.
    pub email: String,
    /// `SMTP`, `EX` (unresolved legacy DN), `MAPIPDL` ...
    pub routing_type: String,
    /// EWS `MailboxType`: `OneOff`, `Mailbox` (directory entry), `Contact`, `PublicDL`, `PrivateDL`, `PublicFolder`.
    pub mailbox_type: String,
    /// The member's contact item on the source (`ItemId` of the `Mailbox`), for the members that are contacts.
    pub source_item: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DistList {
    pub name: String,
    pub file_as: String,
    pub members: Vec<DlMember>,
    pub body: Option<Body>,
    pub categories: Vec<String>,
}

/// More members than any client builds a list with; the rest of a hostile answer is ignored.
pub const MAX_DL_MEMBERS: usize = 20_000;

pub fn parse_distlist(n: &Node, ctx: &ConvertCtx) -> DistList {
    let members = n
        .c("Members")
        .map(|m| {
            m.all("Member")
                .filter_map(|x| x.c("Mailbox"))
                .take(MAX_DL_MEMBERS)
                .map(|mb| {
                    let p = ctx.mailbox(mb);
                    let mut routing = mb.text_of("RoutingType").unwrap_or("SMTP").to_owned();
                    // A resolved legacy DN is an SMTP address now.
                    if routing.eq_ignore_ascii_case("EX") && p.email.contains('@') {
                        routing = "SMTP".into();
                    }
                    DlMember {
                        name: p.name,
                        email: p.email,
                        routing_type: routing,
                        mailbox_type: mb.text_of("MailboxType").unwrap_or("OneOff").to_owned(),
                        source_item: mb.c("ItemId").and_then(|i| i.attr("Id")).map(str::to_owned),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let name = n.text_of("DisplayName").or_else(|| n.text_of("Subject")).unwrap_or_default().to_owned();
    DistList { file_as: n.text_of("FileAs").map(str::to_owned).unwrap_or_else(|| name.clone()), name, members, body: body_of(n), categories: categories_of(n) }
}

impl DistList {
    /// The JSON stored in `item.props` of an `IPM.DistList` item. The keys of the contact model come first (`display_name`,
    /// `file_as`, `body`, `categories`: readers that treat every PIM item as a contact find the name there); the
    /// members are in `members`. `contacts` maps a source contact id to the item id on the target.
    pub fn to_props(&self, contacts: &HashMap<String, i64>) -> Value {
        let members: Vec<Value> = self
            .members
            .iter()
            .map(|m| {
                let mut v = json!({"name": m.name, "email": m.email, "routing_type": m.routing_type, "mailbox_type": m.mailbox_type});
                if let Some(id) = m.source_item.as_ref().and_then(|s| contacts.get(s)) {
                    v["contact_item"] = json!(id);
                }
                v
            })
            .collect();
        let mut v = json!({"display_name": self.name, "file_as": self.file_as, "members": members});
        if let Some(b) = &self.body {
            v["body"] = serde_json::to_value(b).unwrap_or(Value::Null);
        }
        if !self.categories.is_empty() {
            v["categories"] = json!(self.categories);
        }
        v
    }
}

// ------------------------------------------------------------------ tasks and notes

pub fn parse_task(n: &Node) -> (Task, Vec<AttachmentRef>) {
    let mut t = Task {
        subject: n.text_of("Subject").unwrap_or_default().to_owned(),
        body: body_of(n),
        start: dt(n, "StartDate"),
        due: dt(n, "DueDate"),
        complete: n.bool_of("IsComplete").unwrap_or(false),
        completed_at: dt(n, "CompleteDate"),
        importance: n.text_of("Importance").and_then(Importance::from_ews).unwrap_or_default(),
        sensitivity: n.text_of("Sensitivity").and_then(Sensitivity::from_ews).unwrap_or_default(),
        reminder: if n.bool_of("ReminderIsSet").unwrap_or(false) { dt(n, "ReminderDueBy") } else { None },
        categories: categories_of(n),
        ..Default::default()
    };
    if let Some((rec, regen)) = n.c("Recurrence").and_then(|r| recurrence_of(r, t.start.or(t.due))) {
        t.recurrence = Some(rec);
        t.regenerate = regen;
    }
    // Fields the shared model has no slot for travel in `extra`, under snake_case names.
    for (el, key) in [
        ("Status", "status"),
        ("StatusDescription", "status_description"),
        ("Owner", "owner"),
        ("Mileage", "mileage"),
        ("BillingInformation", "billing_information"),
    ] {
        if let Some(v) = n.text_of(el) {
            t.extra.insert(key.into(), json!(v));
        }
    }
    for (el, key) in [("PercentComplete", "percent_complete"), ("TotalWork", "total_work"), ("ActualWork", "actual_work")] {
        if let Some(v) = n.int_of(el) {
            t.extra.insert(key.into(), json!(v));
        }
    }
    if let Some(c) = n.c("Companies") {
        let list: Vec<&str> = c.all("String").map(|s| s.trimmed()).collect();
        if !list.is_empty() {
            t.extra.insert("companies".into(), json!(list));
        }
    }
    (t, attachments_of(n))
}

pub fn parse_note(n: &Node) -> Note {
    let mut note = Note {
        subject: n.text_of("Subject").unwrap_or_default().to_owned(),
        body: body_of(n),
        categories: categories_of(n),
        last_modified: dt(n, "LastModifiedTime"),
        ..Default::default()
    };
    if let Some(color) = ext_prop(n, "0006200e-0000-0000-c000-000000000046:35584").and_then(|v| v.parse::<i64>().ok()) {
        note.extra.insert("color".into(), json!(color));
    }
    if let Some(class) = n.text_of("ItemClass").filter(|c| *c != ex_pim::CLASS_NOTE) {
        note.extra.insert("message_class".into(), json!(class));
    }
    note
}

// ------------------------------------------------------------------ journal

/// The property set of the journal fields (`PSETID_Log`) and of the fields shared with other items (`PSETID_Common`).
pub const LOG_SET: &str = "0006200a-0000-0000-c000-000000000046";
pub const COMMON_SET: &str = "00062008-0000-0000-c000-000000000046";

/// The journal's named properties as EWS asks for them: (set, id, type).
pub const JOURNAL_PROPS: [(&str, u32, &str); 13] = [
    (LOG_SET, 0x8700, "String"),
    (LOG_SET, 0x8706, "SystemTime"),
    (LOG_SET, 0x8707, "Integer"),
    (LOG_SET, 0x8708, "SystemTime"),
    (LOG_SET, 0x870C, "Integer"),
    (LOG_SET, 0x870E, "Boolean"),
    (LOG_SET, 0x870F, "Boolean"),
    (LOG_SET, 0x8710, "Boolean"),
    (LOG_SET, 0x8711, "Boolean"),
    (LOG_SET, 0x8712, "String"),
    (COMMON_SET, 0x8539, "StringArray"),
    (COMMON_SET, 0x8535, "String"),
    (COMMON_SET, 0x8534, "String"),
];

/// A journal entry (`IPM.Activity`): the note-like part and the fields of the log.
#[derive(Debug, Clone, Default)]
pub struct Journal {
    pub note: Note,
    pub class: String,
    pub log_type: Option<String>,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    /// Minutes.
    pub duration: Option<i32>,
    pub flags: Option<i32>,
    pub doc_printed: Option<bool>,
    pub doc_saved: Option<bool>,
    pub doc_routed: Option<bool>,
    pub doc_posted: Option<bool>,
    pub type_desc: Option<String>,
    pub companies: Vec<String>,
    pub billing: Option<String>,
    pub mileage: Option<String>,
}

/// The values of a multi-valued extended property (`<t:Values><t:Value>`).
fn ext_values(n: &Node, key: &str) -> Vec<String> {
    for p in n.all("ExtendedProperty") {
        let Some(uri) = p.c("ExtendedFieldURI") else { continue };
        let set = uri.attr("DistinguishedPropertySetId").or_else(|| uri.attr("PropertySetId")).unwrap_or_default().to_ascii_lowercase();
        let id = uri.attr("PropertyId").or_else(|| uri.attr("PropertyName")).unwrap_or_default();
        if format!("{set}:{id}").eq_ignore_ascii_case(key) {
            return p.c("Values").map(|v| v.all("Value").map(|x| x.trimmed().to_owned()).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
        }
    }
    Vec::new()
}

pub fn parse_journal(n: &Node) -> Journal {
    let mut note = parse_note(n);
    let class = n.text_of("ItemClass").unwrap_or("IPM.Activity").to_owned();
    // The journal keeps its own class in the property item.
    note.extra.insert("message_class".into(), json!(class));
    let raw = |set: &str, id: u32| ext_prop(n, &format!("{set}:{id}")).map(str::trim).filter(|v| !v.is_empty());
    let text = |set: &str, id: u32| raw(set, id).map(str::to_owned);
    let int = |set: &str, id: u32| raw(set, id).and_then(|v| v.parse::<i32>().ok());
    let time = |set: &str, id: u32| raw(set, id).and_then(parse_dt);
    let flag = |set: &str, id: u32| {
        raw(set, id).and_then(|v| match v.to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        })
    };
    let mut j = Journal {
        class,
        log_type: text(LOG_SET, 0x8700),
        start: time(LOG_SET, 0x8706),
        duration: int(LOG_SET, 0x8707),
        end: time(LOG_SET, 0x8708),
        flags: int(LOG_SET, 0x870C),
        doc_printed: flag(LOG_SET, 0x870E),
        doc_saved: flag(LOG_SET, 0x870F),
        doc_routed: flag(LOG_SET, 0x8710),
        doc_posted: flag(LOG_SET, 0x8711),
        type_desc: text(LOG_SET, 0x8712),
        companies: ext_values(n, &format!("{COMMON_SET}:{}", 0x8539)),
        billing: text(COMMON_SET, 0x8535),
        mileage: text(COMMON_SET, 0x8534),
        note,
    };
    // The same fields in the item's JSON, for readers of the property item.
    let mut log = serde_json::Map::new();
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            log.insert(k.into(), v);
        }
    };
    put("type", j.log_type.as_ref().map(|v| json!(v)));
    put("type_description", j.type_desc.as_ref().map(|v| json!(v)));
    put("start", j.start.map(|v| json!(v.to_rfc3339())));
    put("end", j.end.map(|v| json!(v.to_rfc3339())));
    put("duration_minutes", j.duration.map(|v| json!(v)));
    put("flags", j.flags.map(|v| json!(v)));
    put("document_printed", j.doc_printed.map(|v| json!(v)));
    put("document_saved", j.doc_saved.map(|v| json!(v)));
    put("document_routed", j.doc_routed.map(|v| json!(v)));
    put("document_posted", j.doc_posted.map(|v| json!(v)));
    put("companies", (!j.companies.is_empty()).then(|| json!(j.companies)));
    put("billing", j.billing.as_ref().map(|v| json!(v)));
    put("mileage", j.mileage.as_ref().map(|v| json!(v)));
    if !log.is_empty() {
        j.note.extra.insert("journal".into(), Value::Object(log));
    }
    j
}

// ------------------------------------------------------------------ OOF

pub fn parse_oof(n: &Node) -> ex_pim::Oof {
    use ex_pim::{Audience, Oof, OofState};
    let reply = |name: &str| n.c(name).and_then(|r| r.c("Message")).map(|m| m.text.trim().to_owned()).unwrap_or_default();
    Oof {
        state: n.text_of("OofState").and_then(OofState::from_ews).unwrap_or_default(),
        start: n.c("Duration").and_then(|d| dt(d, "StartTime")),
        end: n.c("Duration").and_then(|d| dt(d, "EndTime")),
        internal_reply: reply("InternalReply"),
        external_reply: reply("ExternalReply"),
        external_audience: n.text_of("ExternalAudience").and_then(Audience::from_ews).unwrap_or(Audience::All),
        ..Default::default()
    }
}

/// A generic JSON rendering of an XML subtree (for exporting inbox rules and distribution lists).
pub fn node_json(n: &Node) -> Value {
    let mut m = serde_json::Map::new();
    for (k, v) in &n.attrs {
        m.insert(format!("@{k}"), json!(v));
    }
    let text = n.text.trim();
    if n.children.is_empty() {
        if m.is_empty() {
            return json!(text);
        }
        if !text.is_empty() {
            m.insert("#text".into(), json!(text));
        }
        return Value::Object(m);
    }
    for c in &n.children {
        let v = node_json(c);
        match m.get_mut(&c.name) {
            Some(Value::Array(a)) => a.push(v),
            Some(old) => {
                let first = old.take();
                *old = Value::Array(vec![first, v]);
            }
            None => {
                m.insert(c.name.clone(), v);
            }
        }
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml;
    use chrono::TimeZone;

    #[test]
    fn only_classes_the_target_serves_as_messages_are_kept() {
        for c in ["IPM.Note", "IPM.Note.SMIME.MultipartSigned", "REPORT.IPM.Note.NDR", "IPM.Schedule.Meeting.Request", "ipm.note.x", "IPM.Post", "IPM.Post.Reply", "IPM.Document.pdf", "ipm.document.Word.Document.12"] {
            assert_eq!(target_class(c), c);
        }
        for c in ["IPM.Activity", "IPM.Postcard", "IPM.Document", "", "IPM.Note bad", "IPM.Appointment"] {
            assert_eq!(target_class(c), "IPM.Note", "{c}");
        }
    }

    fn p(s: &str) -> Node {
        xml::parse(s.as_bytes()).unwrap()
    }

    #[test]
    fn mail_flags_and_metadata() {
        let n = p(r#"<t:Message xmlns:t="t"><t:MimeContent CharacterSet="UTF-8">RnJvbTogYUBiCgpoaQ==</t:MimeContent><t:ItemId Id="X"/><t:ItemClass>IPM.Note</t:ItemClass><t:Subject>Gr&#252;&#223;e</t:Subject>
<t:DateTimeReceived>2026-12-01T10:00:00Z</t:DateTimeReceived><t:Importance>High</t:Importance><t:Categories><t:String>Red</t:String><t:String>Blue</t:String></t:Categories>
<t:IsDraft>false</t:IsDraft><t:Flag><t:FlagStatus>Flagged</t:FlagStatus><t:StartDate>2026-12-02T00:00:00Z</t:StartDate><t:DueDate>2026-12-05T00:00:00Z</t:DueDate></t:Flag><t:IsRead>true</t:IsRead>
<t:ReminderIsSet>true</t:ReminderIsSet><t:ReminderDueBy>2026-12-03T08:00:00Z</t:ReminderDueBy><t:ReminderMinutesBeforeStart>30</t:ReminderMinutesBeforeStart>
<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x1081" PropertyType="Integer"/><t:Value>103</t:Value></t:ExtendedProperty></t:Message>"#);
        let m = parse_mail(&n).unwrap();
        assert_eq!(m.mime, b"From: a@b\n\nhi");
        assert_eq!(m.subject, "Grüße");
        assert_eq!(m.categories, vec!["Red", "Blue"]);
        assert_eq!(m.importance, Importance::High);
        assert_eq!(m.received, Some(Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap()));
        assert_eq!(m.flag.status, FlagStatus::Flagged);
        assert_eq!(m.flag.start, Some(Utc.with_ymd_and_hms(2026, 12, 2, 0, 0, 0).unwrap()));
        assert_eq!(m.flag.due, Some(Utc.with_ymd_and_hms(2026, 12, 5, 0, 0, 0).unwrap()));
        assert_eq!(m.flag.complete, None);
        assert!(m.reminder_set);
        assert_eq!(m.reminder_due, Some(Utc.with_ymd_and_hms(2026, 12, 3, 8, 0, 0).unwrap()));
        assert_eq!(m.reminder_minutes, Some(30));
        let f = mail_flags(&m);
        assert!(f.contains(Flags::SEEN) && f.contains(Flags::FLAGGED) && f.contains(Flags::ANSWERED));
        assert!(!f.contains(Flags::DRAFT) && !f.contains(Flags::FORWARDED));
        assert!(parse_mail(&p(r#"<t:Message xmlns:t="t"/>"#)).is_err());
    }

    #[test]
    fn completed_flag_and_unset_reminder() {
        let m = parse_mail(&p(r#"<t:Message xmlns:t="t"><t:MimeContent>aGk=</t:MimeContent><t:Subject>x</t:Subject>
<t:Flag><t:FlagStatus>Complete</t:FlagStatus><t:CompleteDate>2026-12-04T12:00:00Z</t:CompleteDate></t:Flag>
<t:ReminderIsSet>false</t:ReminderIsSet><t:ReminderDueBy>2026-12-03T08:00:00Z</t:ReminderDueBy><t:ReminderMinutesBeforeStart>30</t:ReminderMinutesBeforeStart></t:Message>"#))
        .unwrap();
        assert_eq!(m.flag.status, FlagStatus::Complete);
        assert_eq!(m.flag.complete, Some(Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap()));
        assert!(!m.reminder_set);
        // A reminder that is off carries no time and no delta, even if the source sent them.
        assert_eq!((m.reminder_due, m.reminder_minutes), (None, None));
        assert!(!mail_flags(&m).contains(Flags::FLAGGED));
        assert!(mail_flags(&m).contains(Flags::FLAG_COMPLETE));
    }

    const MASTER: &str = r#"<t:CalendarItem xmlns:t="t"><t:ItemId Id="M1" ChangeKey="c"/><t:ItemClass>IPM.Appointment</t:ItemClass><t:Subject>Weekly sync</t:Subject><t:Sensitivity>Private</t:Sensitivity>
<t:Body BodyType="HTML">&lt;html&gt;&lt;body&gt;agenda&lt;/body&gt;&lt;/html&gt;</t:Body>
<t:Attachments><t:FileAttachment><t:AttachmentId Id="A1"/><t:Name>agenda.txt</t:Name><t:ContentType>text/plain</t:ContentType><t:Size>5</t:Size><t:IsInline>false</t:IsInline></t:FileAttachment></t:Attachments>
<t:Categories><t:String>Work</t:String></t:Categories><t:ReminderIsSet>true</t:ReminderIsSet><t:ReminderMinutesBeforeStart>15</t:ReminderMinutesBeforeStart>
<t:UID>040000008200E00074C5B7101A82E00800000000AABB</t:UID>
<t:Start>2026-12-07T08:00:00Z</t:Start><t:End>2026-12-07T09:00:00Z</t:End><t:IsAllDayEvent>false</t:IsAllDayEvent><t:LegacyFreeBusyStatus>Busy</t:LegacyFreeBusyStatus>
<t:Location>Room 1</t:Location><t:IsMeeting>true</t:IsMeeting><t:IsCancelled>false</t:IsCancelled><t:IsRecurring>true</t:IsRecurring><t:MeetingRequestWasSent>true</t:MeetingRequestWasSent>
<t:IsResponseRequested>true</t:IsResponseRequested><t:CalendarItemType>RecurringMaster</t:CalendarItemType><t:MyResponseType>Organizer</t:MyResponseType>
<t:Organizer><t:Mailbox><t:Name>Re Test</t:Name><t:EmailAddress>reatest1@contoso.com</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:Organizer>
<t:RequiredAttendees><t:Attendee><t:Mailbox><t:Name>Re Two</t:Name><t:EmailAddress>/O=X/CN=RECIPIENTS/CN=two</t:EmailAddress><t:RoutingType>EX</t:RoutingType></t:Mailbox><t:ResponseType>Accept</t:ResponseType></t:Attendee></t:RequiredAttendees>
<t:OptionalAttendees><t:Attendee><t:Mailbox><t:Name>Ext</t:Name><t:EmailAddress>ext@example.org</t:EmailAddress><t:RoutingType>SMTP</t:RoutingType></t:Mailbox><t:ResponseType>NoResponseReceived</t:ResponseType></t:Attendee></t:OptionalAttendees>
<t:AppointmentSequenceNumber>3</t:AppointmentSequenceNumber><t:AppointmentState>1</t:AppointmentState>
<t:Recurrence><t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Monday Wednesday</t:DaysOfWeek><t:FirstDayOfWeek>Monday</t:FirstDayOfWeek></t:WeeklyRecurrence><t:EndDateRecurrence><t:StartDate>2026-12-07+01:00</t:StartDate><t:EndDate>2027-01-31+01:00</t:EndDate></t:EndDateRecurrence></t:Recurrence>
<t:ModifiedOccurrences><t:Occurrence><t:ItemId Id="O1" ChangeKey="c"/><t:Start>2026-12-09T10:00:00Z</t:Start><t:End>2026-12-09T11:00:00Z</t:End><t:OriginalStart>2026-12-09T08:00:00Z</t:OriginalStart></t:Occurrence></t:ModifiedOccurrences>
<t:DeletedOccurrences><t:DeletedOccurrence><t:Start>2026-12-14T08:00:00Z</t:Start></t:DeletedOccurrence></t:DeletedOccurrences>
<t:StartTimeZone Id="W. Europe Standard Time" Name="(UTC+01:00) Amsterdam, Berlin"/>
<t:ExtendedProperty><t:ExtendedFieldURI DistinguishedPropertySetId="Meeting" PropertyId="3" PropertyType="Binary"/><t:Value>R09CSUQ=</t:Value></t:ExtendedProperty>
<t:ExtendedProperty><t:ExtendedFieldURI DistinguishedPropertySetId="Meeting" PropertyId="35" PropertyType="Binary"/><t:Value>BAAAAIIA4AB0xbcQGoLgCAAAAAAA</t:Value></t:ExtendedProperty></t:CalendarItem>"#;

    #[test]
    fn source_zones_resolve_to_names_readers_know() {
        let z = |id: Option<&str>, name: Option<&str>| resolve_src_zone(&SrcZone { id: id.map(str::to_owned), name: name.map(str::to_owned) }).map(|(i, _)| i);
        assert_eq!(z(Some("tzone://Microsoft/Utc"), Some("UTC")).as_deref(), Some("UTC"));
        assert_eq!(z(Some("Pacific Standard Time"), None).as_deref(), Some("Pacific Standard Time"));
        // A zone with an id of its own (a custom definition) is found by its display name when that names a Windows zone.
        assert_eq!(z(Some("tzone://Microsoft/Custom"), Some("(UTC-08:00) Pacific Time (US & Canada)")).as_deref(), Some("Pacific Standard Time"));
        assert_eq!(z(Some("tzone://Microsoft/Custom"), Some("Customized Time Zone")), None);
        assert_eq!(z(None, None), None);
    }

    #[test]
    fn calendar_master_with_recurrence_exceptions_and_ids() {
        let mut ctx = ConvertCtx { own_addresses: vec!["reatest1@contoso.com".into()], ..Default::default() };
        ctx.resolved.insert("/o=x/cn=recipients/cn=two".into(), "reatest2@contoso.com".into());
        assert_eq!(legacy_addresses(&p(MASTER)), vec!["/O=X/CN=RECIPIENTS/CN=two"]);
        let cp = parse_calendar(&p(MASTER), &ctx);
        let c = &cp.item;
        assert_eq!(cp.item_type, "RecurringMaster");
        assert_eq!(c.subject, "Weekly sync");
        assert_eq!(c.uid, "040000008200E00074C5B7101A82E00800000000AABB");
        assert_eq!(c.global_object_id.as_deref(), Some("R09CSUQ="));
        assert_eq!(c.timezone.as_deref(), Some("W. Europe Standard Time"));
        assert_eq!(c.sensitivity, Sensitivity::Private);
        assert_eq!(c.reminder_minutes, Some(15));
        assert_eq!(c.sequence, 3);
        assert!(c.is_meeting && !c.is_received);
        assert_eq!(c.my_response, Some(ResponseStatus::Organizer));
        assert_eq!(c.organizer.as_ref().unwrap().email, "reatest1@contoso.com");
        assert_eq!(c.attendees.len(), 2);
        assert_eq!(c.attendees[0], Attendee { name: "Re Two".into(), email: "reatest2@contoso.com".into(), kind: AttendeeKind::Required, response: ResponseStatus::Accepted });
        assert_eq!(c.attendees[1].kind, AttendeeKind::Optional);
        assert_eq!(c.body.as_ref().unwrap().kind, ex_pim::BodyKind::Html);
        let r = c.recurrence.as_ref().unwrap();
        assert_eq!(r.pattern, RecurrencePattern::Weekly { days: vec![Weekday::Monday, Weekday::Wednesday] });
        assert_eq!(r.first_day_of_week, Some(Weekday::Monday));
        assert_eq!(r.range, RecurrenceRange::Until { date: Utc.with_ymd_and_hms(2027, 1, 31, 0, 0, 0).unwrap() });
        assert_eq!(c.deleted_occurrences, vec![Utc.with_ymd_and_hms(2026, 12, 14, 8, 0, 0).unwrap()]);
        assert_eq!(cp.modified, vec![OccurrenceRef { id: "O1".into(), original_start: Some(Utc.with_ymd_and_hms(2026, 12, 9, 8, 0, 0).unwrap()) }]);
        assert_eq!(cp.attachments.len(), 1);
        assert_eq!(cp.attachments[0].name, "agenda.txt");
        // The model round-trips through item props.
        assert_eq!(CalendarItem::from_props(&c.to_props()), *c);
    }

    #[test]
    fn uid_falls_back_to_clean_global_object_id_and_received_flag() {
        let n = p(r#"<t:CalendarItem xmlns:t="t"><t:Subject>x</t:Subject><t:IsMeeting>true</t:IsMeeting>
<t:Organizer><t:Mailbox><t:Name>Boss</t:Name><t:EmailAddress>boss@x.test</t:EmailAddress></t:Mailbox></t:Organizer>
<t:ExtendedProperty><t:ExtendedFieldURI DistinguishedPropertySetId="Meeting" PropertyId="35" PropertyType="Binary"/><t:Value>BAAAAA==</t:Value></t:ExtendedProperty></t:CalendarItem>"#);
        let cp = parse_calendar(&n, &ConvertCtx { own_addresses: vec!["me@x.test".into()], ..Default::default() });
        assert_eq!(cp.item.uid, "04000000");
        assert!(cp.item.is_received);
        assert_eq!(cp.item.my_response, None);
    }

    #[test]
    fn exception_from_occurrence_item() {
        let n = p(r#"<t:CalendarItem xmlns:t="t"><t:Subject>Moved</t:Subject><t:Start>2026-12-09T10:00:00Z</t:Start><t:End>2026-12-09T11:00:00Z</t:End><t:OriginalStart>2026-12-09T08:00:00Z</t:OriginalStart>
<t:Location>Room 2</t:Location><t:ReminderIsSet>false</t:ReminderIsSet><t:CalendarItemType>Exception</t:CalendarItemType></t:CalendarItem>"#);
        let e = parse_exception(&n, &OccurrenceRef { id: "O1".into(), original_start: None }, &ConvertCtx::default());
        assert_eq!(e.subject, "Moved");
        assert_eq!(e.location, "Room 2");
        assert_eq!(e.original_start, Some(Utc.with_ymd_and_hms(2026, 12, 9, 8, 0, 0).unwrap()));
        assert_eq!(e.reminder_minutes, None);
    }

    #[test]
    fn recurrence_patterns() {
        let r = |x: &str| recurrence_of(&p(&format!(r#"<t:Recurrence xmlns:t="t">{x}</t:Recurrence>"#)), None).unwrap().0;
        assert_eq!(r("<t:DailyRecurrence><t:Interval>2</t:Interval></t:DailyRecurrence><t:NumberedRecurrence><t:StartDate>2026-01-01Z</t:StartDate><t:NumberOfOccurrences>10</t:NumberOfOccurrences></t:NumberedRecurrence>"),
            Recurrence { pattern: RecurrencePattern::Daily, interval: 2, range: RecurrenceRange::Count { occurrences: 10 }, first_day_of_week: None });
        assert_eq!(r("<t:RelativeMonthlyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>Tuesday</t:DaysOfWeek><t:DayOfWeekIndex>Last</t:DayOfWeekIndex></t:RelativeMonthlyRecurrence><t:NoEndRecurrence><t:StartDate>2026-01-01Z</t:StartDate></t:NoEndRecurrence>").pattern,
            RecurrencePattern::MonthlyByWeekday { week: 5, days: vec![Weekday::Tuesday] });
        assert_eq!(r("<t:AbsoluteYearlyRecurrence><t:DayOfMonth>24</t:DayOfMonth><t:Month>December</t:Month></t:AbsoluteYearlyRecurrence>").pattern, RecurrencePattern::YearlyByDate { month: 12, day: 24 });
        assert_eq!(r("<t:RelativeYearlyRecurrence><t:DaysOfWeek>Weekday</t:DaysOfWeek><t:DayOfWeekIndex>First</t:DayOfWeekIndex><t:Month>March</t:Month></t:RelativeYearlyRecurrence>").pattern,
            RecurrencePattern::YearlyByWeekday { month: 3, week: 1, days: ex_pim::WEEKDAYS.to_vec() });
        assert_eq!(r("<t:AbsoluteMonthlyRecurrence><t:Interval>3</t:Interval><t:DayOfMonth>31</t:DayOfMonth></t:AbsoluteMonthlyRecurrence>").pattern, RecurrencePattern::MonthlyByDate { day: 31 });
        let anchor = Some(Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap()); // a Monday
        let (rec, regen) = recurrence_of(&p(r#"<t:Recurrence xmlns:t="t"><t:WeeklyRegeneration><t:Interval>2</t:Interval></t:WeeklyRegeneration></t:Recurrence>"#), anchor).unwrap();
        assert!(regen);
        assert_eq!(rec.pattern, RecurrencePattern::Weekly { days: vec![Weekday::Monday] });
        assert!(recurrence_of(&p(r#"<t:Recurrence xmlns:t="t"/>"#), None).is_none());
    }

    #[test]
    fn contact_fields() {
        let n = p(r#"<t:Contact xmlns:t="t"><t:ItemClass>IPM.Contact</t:ItemClass><t:Subject>Anna</t:Subject><t:FileAs>Lee, Anna</t:FileAs><t:DisplayName>Anna Lee</t:DisplayName><t:GivenName>Anna</t:GivenName><t:Surname>Lee</t:Surname>
<t:CompleteName><t:Title>Dr.</t:Title><t:FirstName>Anna</t:FirstName></t:CompleteName><t:CompanyName>ACME</t:CompanyName>
<t:EmailAddresses><t:Entry Key="EmailAddress1" Name="Anna" RoutingType="SMTP">anna@acme.test</t:Entry><t:Entry Key="EmailAddress2"/></t:EmailAddresses>
<t:PhoneNumbers><t:Entry Key="MobilePhone">+49 170 1</t:Entry><t:Entry Key="BusinessPhone">+49 30 2</t:Entry></t:PhoneNumbers>
<t:PhysicalAddresses><t:Entry Key="Business"><t:Street>Main St 1</t:Street><t:City>Berlin</t:City><t:CountryOrRegion>Germany</t:CountryOrRegion><t:PostalCode>10115</t:PostalCode></t:Entry></t:PhysicalAddresses>
<t:Birthday>1980-05-10T00:00:00Z</t:Birthday><t:Children><t:String>Max</t:String></t:Children><t:Categories><t:String>VIP</t:String></t:Categories>
<t:Attachments><t:FileAttachment><t:AttachmentId Id="P1"/><t:Name>ContactPicture.jpg</t:Name><t:ContentType>image/jpeg</t:ContentType><t:Size>3</t:Size><t:IsContactPhoto>true</t:IsContactPhoto></t:FileAttachment></t:Attachments></t:Contact>"#);
        let (c, atts) = parse_contact(&n);
        assert_eq!(c.prefix, "Dr.");
        assert_eq!(c.emails.len(), 1);
        assert_eq!(c.emails["EmailAddress1"], "anna@acme.test");
        assert_eq!(c.phones["MobilePhone"], "+49 170 1");
        assert_eq!(c.addresses["Business"].city, "Berlin");
        assert_eq!(c.addresses["Business"].postal_code, "10115");
        assert_eq!(c.children, vec!["Max"]);
        assert_eq!(c.categories, vec!["VIP"]);
        assert_eq!(c.birthday, Some(Utc.with_ymd_and_hms(1980, 5, 10, 0, 0, 0).unwrap()));
        assert!(atts[0].is_contact_photo);
        assert_eq!(contact_subject(&c, "x"), "Lee, Anna");
        assert_eq!(Contact::from_props(&c.to_props()), c);
    }

    #[test]
    fn task_and_note() {
        let n = p(r#"<t:Task xmlns:t="t"><t:Subject>Pay</t:Subject><t:Importance>High</t:Importance><t:IsComplete>false</t:IsComplete><t:StartDate>2026-12-07T00:00:00Z</t:StartDate><t:DueDate>2026-12-08T00:00:00Z</t:DueDate>
<t:Status>InProgress</t:Status><t:PercentComplete>40</t:PercentComplete><t:Owner>Re</t:Owner><t:ReminderIsSet>true</t:ReminderIsSet><t:ReminderDueBy>2026-12-08T07:00:00Z</t:ReminderDueBy>
<t:Recurrence><t:DailyRegeneration><t:Interval>3</t:Interval></t:DailyRegeneration><t:NoEndRecurrence><t:StartDate>2026-12-07Z</t:StartDate></t:NoEndRecurrence></t:Recurrence></t:Task>"#);
        let (t, _) = parse_task(&n);
        assert_eq!(t.importance, Importance::High);
        assert!(t.regenerate);
        assert_eq!(t.recurrence.as_ref().unwrap().interval, 3);
        assert_eq!(t.extra["status"], "InProgress");
        assert_eq!(t.extra["percent_complete"], 40);
        assert!(t.reminder.is_some());
        let note = parse_note(&p(r#"<t:Message xmlns:t="t"><t:ItemClass>IPM.StickyNote</t:ItemClass><t:Subject>Buy milk</t:Subject><t:Body BodyType="Text">2 liters</t:Body>
<t:LastModifiedTime>2026-12-02T10:00:00Z</t:LastModifiedTime><t:ExtendedProperty><t:ExtendedFieldURI PropertySetId="0006200e-0000-0000-c000-000000000046" PropertyId="35584" PropertyType="Integer"/><t:Value>3</t:Value></t:ExtendedProperty></t:Message>"#));
        assert_eq!(note.subject, "Buy milk");
        assert_eq!(note.body, Some(Body::text("2 liters")));
        assert_eq!(note.extra["color"], 3);
        assert!(note.last_modified.is_some());
    }

    #[test]
    fn oof_and_json_and_attachments() {
        let o = parse_oof(&p(r#"<t:OofSettings xmlns:t="t"><t:OofState>Scheduled</t:OofState><t:ExternalAudience>Known</t:ExternalAudience><t:Duration><t:StartTime>2026-12-10T00:00:00Z</t:StartTime><t:EndTime>2026-12-20T00:00:00Z</t:EndTime></t:Duration>
<t:InternalReply><t:Message>&lt;html&gt;in&lt;/html&gt;</t:Message></t:InternalReply><t:ExternalReply><t:Message>out</t:Message></t:ExternalReply></t:OofSettings>"#));
        assert_eq!(o.state, ex_pim::OofState::Scheduled);
        assert_eq!(o.external_audience, ex_pim::Audience::Known);
        assert_eq!(o.internal_reply, "<html>in</html>");
        assert!(o.start.is_some() && o.end.is_some());
        let j = node_json(&p(r#"<r a="1"><x>1</x><x>2</x><y><z>t</z></y></r>"#));
        assert_eq!(j, json!({"@a": "1", "x": ["1", "2"], "y": {"z": "t"}}));
        let r = AttachmentRef { id: "A".into(), name: "a.txt".into(), content_type: "text/plain".into(), content_id: None, size: 2, inline: false, is_contact_photo: false, kind: "FileAttachment".into() };
        let a = attachment_data(&r, &p(r#"<t:FileAttachment xmlns:t="t"><t:Content>aGk=</t:Content></t:FileAttachment>"#)).unwrap();
        assert_eq!((a.size, a.data.as_str()), (2, "aGk="));
        let a = attachment_data(&r, &p(r#"<t:ItemAttachment xmlns:t="t"><t:Message><t:MimeContent>aGk=</t:MimeContent></t:Message></t:ItemAttachment>"#)).unwrap();
        assert_eq!((a.content_type.as_str(), a.name.as_str()), ("message/rfc822", "a.txt.eml"));
    }

    #[test]
    fn distribution_list() {
        let d = parse_distlist(&p(r#"<t:DistributionList xmlns:t="t"><t:DisplayName>Team</t:DisplayName><t:Members><t:Member><t:Mailbox><t:Name>A</t:Name><t:EmailAddress>a@x.test</t:EmailAddress></t:Mailbox></t:Member></t:Members></t:DistributionList>"#), &ConvertCtx::default());
        assert_eq!(d.name, "Team");
        assert_eq!(d.members, vec![DlMember { name: "A".into(), email: "a@x.test".into(), routing_type: "SMTP".into(), mailbox_type: "OneOff".into(), source_item: None }]);
    }
}
