use crate::{Body, Importance, Sensitivity, Weekday, props_methods};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Person {
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttendeeKind {
    #[default]
    Required,
    Optional,
    Resource,
}

impl AttendeeKind {
    /// EAS `AttendeeType` (1 required, 2 optional, 3 resource).
    pub fn eas(self) -> i64 {
        self as i64 + 1
    }
    pub fn from_eas(v: i64) -> Self {
        match v {
            2 => Self::Optional,
            3 => Self::Resource,
            _ => Self::Required,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseStatus {
    #[default]
    Unknown,
    Organizer,
    Tentative,
    Accepted,
    Declined,
    NotResponded,
}

impl ResponseStatus {
    /// EWS `ResponseType`.
    pub fn ews_name(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Organizer => "Organizer",
            Self::Tentative => "Tentative",
            Self::Accepted => "Accept",
            Self::Declined => "Decline",
            Self::NotResponded => "NoResponseReceived",
        }
    }
    pub fn from_ews(s: &str) -> Self {
        match s.trim() {
            "Organizer" => Self::Organizer,
            "Tentative" => Self::Tentative,
            "Accept" => Self::Accepted,
            "Decline" => Self::Declined,
            "NoResponseReceived" => Self::NotResponded,
            _ => Self::Unknown,
        }
    }
    /// EAS `AttendeeStatus` / `ResponseType` (0 unknown, 1 organizer, 2 tentative, 3 accept, 4 decline, 5 not responded).
    pub fn eas(self) -> i64 {
        match self {
            Self::Unknown => 0,
            Self::Organizer => 1,
            Self::Tentative => 2,
            Self::Accepted => 3,
            Self::Declined => 4,
            Self::NotResponded => 5,
        }
    }
    pub fn from_eas(v: i64) -> Self {
        match v {
            1 => Self::Organizer,
            2 => Self::Tentative,
            3 => Self::Accepted,
            4 => Self::Declined,
            5 => Self::NotResponded,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Attendee {
    pub name: String,
    pub email: String,
    pub kind: AttendeeKind,
    pub response: ResponseStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyStatus {
    Free,
    Tentative,
    #[default]
    Busy,
    OutOfOffice,
    WorkingElsewhere,
}

impl BusyStatus {
    /// EWS `LegacyFreeBusyStatus`.
    pub fn ews_name(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Tentative => "Tentative",
            Self::Busy => "Busy",
            Self::OutOfOffice => "OOF",
            Self::WorkingElsewhere => "WorkingElsewhere",
        }
    }
    pub fn from_ews(s: &str) -> Option<Self> {
        match s.trim() {
            "Free" => Some(Self::Free),
            "Tentative" => Some(Self::Tentative),
            "Busy" => Some(Self::Busy),
            "OOF" => Some(Self::OutOfOffice),
            "WorkingElsewhere" => Some(Self::WorkingElsewhere),
            _ => None,
        }
    }
    /// EAS `BusyStatus` (0 free, 1 tentative, 2 busy, 3 out of office, 4 working elsewhere).
    pub fn eas(self) -> i64 {
        match self {
            Self::Free => 0,
            Self::Tentative => 1,
            Self::Busy => 2,
            Self::OutOfOffice => 3,
            Self::WorkingElsewhere => 4,
        }
    }
    pub fn from_eas(v: i64) -> Self {
        match v {
            0 => Self::Free,
            1 => Self::Tentative,
            3 => Self::OutOfOffice,
            4 => Self::WorkingElsewhere,
            _ => Self::Busy,
        }
    }
}

/// Recurrence in a protocol-neutral form (both EAS `Recurrence` and EWS `Recurrence` convert to and from it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recurrence {
    pub pattern: RecurrencePattern,
    /// Every n days / weeks / months / years.
    #[serde(default = "one")]
    pub interval: u32,
    #[serde(default)]
    pub range: RecurrenceRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_day_of_week: Option<Weekday>,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecurrencePattern {
    Daily,
    Weekly { days: Vec<Weekday> },
    /// Day of the month (1..=31).
    MonthlyByDate { day: u8 },
    /// `week` 1..=4, or 5 for the last; `days` is a single day, or a set for "weekday" / "weekend day" / "day".
    MonthlyByWeekday { week: u8, days: Vec<Weekday> },
    YearlyByDate { month: u8, day: u8 },
    YearlyByWeekday { month: u8, week: u8, days: Vec<Weekday> },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecurrenceRange {
    #[default]
    NoEnd,
    /// Last day of the series (UTC). A date-only value (midnight UTC, or midnight in the series zone) includes
    /// the whole local day; any other value is compared as an instant with the occurrence start.
    Until { date: DateTime<Utc> },
    Count { occurrences: u32 },
}

/// Yearly time-zone transition in `SYSTEMTIME` style (MS-ASDTYPE `TIME_ZONE_INFORMATION`, MS-OXOCAL `TZRULE`):
/// "the `week`-th `weekday` of `month` at `hour:minute:second` local time" (`week` 5 = last), or, when `year`
/// and `day` are set, one absolute date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneTransition {
    /// 1..=12.
    pub month: u8,
    /// 1..=4, or 5 for the last such weekday of the month. Ignored for absolute dates.
    pub week: u8,
    pub weekday: Weekday,
    pub hour: u8,
    pub minute: u8,
    #[serde(default)]
    pub second: u8,
    /// Absolute (one-off) transition: the year; `day` is then the day of the month.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day: Option<u8>,
}

/// One set of yearly rules of a rule-based time zone, valid from `from_year` on.
/// Biases are in minutes with the Windows sign: `UTC = local + bias`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoneRule {
    /// First year the rule applies to (`0`: since forever).
    pub from_year: i32,
    pub bias: i32,
    pub standard_bias: i32,
    pub daylight_bias: i32,
    /// When standard time begins (the end of daylight saving time); `None` for zones without DST.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standard_start: Option<ZoneTransition>,
    /// When daylight saving time begins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub daylight_start: Option<ZoneTransition>,
}

/// A time zone given by rules rather than by a name (EWS `TimeZoneDefinition`, ActiveSync
/// `TIME_ZONE_INFORMATION`, MAPI `PidLidAppointmentTimeZoneDefinitionRecur`, iCalendar `VTIMEZONE`).
/// `ex-cal` turns it into a calendar-aware zone and finds the matching IANA zone where one exists.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoneRules {
    /// Zone id / key name (a Windows name such as `W. Europe Standard Time`, an IANA name, or a custom id).
    pub name: String,
    pub standard_name: String,
    pub daylight_name: String,
    /// Rules ordered by `from_year`.
    pub rules: Vec<ZoneRule>,
}

/// Per-attendee details iCalendar and meeting messages carry beyond [`Attendee`]. Matched to the attendee
/// by e-mail address (case-insensitive).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AttendeeDetail {
    pub email: String,
    /// iCalendar `CUTYPE`: `INDIVIDUAL`, `GROUP`, `RESOURCE`, `ROOM`, `UNKNOWN`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cutype: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rsvp: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delegated_to: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delegated_from: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_by: Option<String>,
    /// When the attendee's reply was recorded (organizer side).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_time: Option<DateTime<Utc>>,
    /// Comment the attendee sent with the reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Counter proposal the attendee sent (organizer side).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposed_start: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposed_end: Option<DateTime<Utc>>,
}

/// An attachment carried inline by a non-MIME item (appointment, contact, task); `data` is base64.
/// Protocols do not render these yet (message attachments live in the MIME); they keep migrated data.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PimAttachment {
    /// Persistent id of the attachment inside its item (ActiveSync `16:E:` FileReference); empty until a client change
    /// saved the item. It follows the attachment, not its position, so deleting another one never moves it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    pub content_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_id: Option<String>,
    pub inline: bool,
    /// Size of the decoded content in bytes.
    pub size: u64,
    /// Base64 content.
    pub data: String,
}

/// One modified occurrence (recurrence exception) of a recurring appointment. It carries the complete
/// values of that occurrence (not a diff), so a renderer can show it without consulting the master.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CalendarException {
    /// Start of the occurrence this exception replaces, as the pattern generates it (EAS `ExceptionStartTime`,
    /// EWS `OriginalStart`, iCalendar `RECURRENCE-ID`).
    pub original_start: Option<DateTime<Utc>>,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    pub all_day: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subject: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub location: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Body>,
    pub busy: BusyStatus,
    pub sensitivity: Sensitivity,
    /// Minutes before the start; `None` means no reminder.
    pub reminder_minutes: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attendees: Vec<Attendee>,
    /// Attachments of this occurrence. Empty means it shows the series' attachments (a modified occurrence usually
    /// differs in its times, not in what is attached); Exchange keeps the occurrence's own attachment collection,
    /// which the occurrence's EWS item returns.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<PimAttachment>,
    /// `AppointmentReplyTime` of the occurrence: when the attendee answered it (set by the response, not by a client).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_time: Option<DateTime<Utc>>,
    /// `CreationTime` of the exception's embedded message (EAS `DtStamp` of an exception before 16.0); only exceptions
    /// the server itself made (a response to one occurrence) have it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<DateTime<Utc>>,
    /// `LastModifiedTime` of the exception's embedded message (EAS `DtStamp` of an exception from 16.0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<DateTime<Utc>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CalendarException {
    /// The occurrence this exception makes of `master`: the exception's own values over the master's, without the
    /// recurrence. What an EWS `Exception` item and the embedded message of a MAPI exception attachment show.
    // The occurrence's properties are the exception's where
    // it has them, the master's elsewhere.
    pub fn applied_to(&self, master: &CalendarItem) -> CalendarItem {
        let mut occ = master.clone();
        occ.recurrence = None;
        occ.exceptions.clear();
        occ.deleted_occurrences.clear();
        occ.start = self.start.or(master.start);
        occ.end = self.end.or(master.end);
        occ.all_day = self.all_day;
        if !self.subject.is_empty() {
            occ.subject = self.subject.clone();
        }
        if !self.location.is_empty() {
            occ.location = self.location.clone();
        }
        if self.body.is_some() {
            occ.body = self.body.clone();
        }
        occ.busy = self.busy;
        occ.sensitivity = self.sensitivity;
        occ.reminder_minutes = self.reminder_minutes;
        if !self.categories.is_empty() {
            occ.categories = self.categories.clone();
        }
        if !self.attendees.is_empty() {
            occ.attendees = self.attendees.clone();
        }
        if !self.attachments.is_empty() {
            occ.attachments = self.attachments.clone();
        }
        occ
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CalendarItem {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub uid: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub subject: String,
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    pub all_day: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub location: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Body>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organizer: Option<Person>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attendees: Vec<Attendee>,
    /// Minutes before the start; `None` means no reminder.
    pub reminder_minutes: Option<u32>,
    pub busy: BusyStatus,
    pub sensitivity: Sensitivity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurrence: Option<Recurrence>,
    /// Time zone id the item's start (and the recurrence pattern) is expressed in: a Windows name such as
    /// `W. Europe Standard Time`, an IANA name such as `Europe/Berlin`, or `UTC`. Recurrences are expanded in
    /// local time of this zone (`ex_cal::Series`), so a series keeps its wall-clock time across DST changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Time zone of the end time when it differs from `timezone` (EWS `EndTimeZone`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_timezone: Option<String>,
    /// Rule-based definition of `timezone` when the client sent one that has no known name (kept so the zone
    /// can be handed back unchanged). `ex_cal::Zone::for_item` prefers a named zone and uses this as a fallback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone_rules: Option<ZoneRules>,
    /// iCalendar attendee parameters (`CUTYPE`, `RSVP`, delegation, reply time) by e-mail address.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attendee_details: Vec<AttendeeDetail>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// `OwnerCriticalChangeTime`: the `DTSTAMP` of requests, updates and cancellations.
    pub dtstamp: Option<DateTime<Utc>>,
    /// `AttendeeCriticalChangeTime`: the `DTSTAMP` of replies and counter proposals.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attendee_critical_change: Option<DateTime<Utc>>,
    /// `AppointmentReplyTime`: when the user answered this meeting (`RespondToMeetingRequest`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_time: Option<DateTime<Utc>>,
    /// `LastModifiedTime` (set by the store): the `DTSTAMP` when no critical-change time applies. Filled from the
    /// item row when the item is read (`item.modified_ms`), never written back into the stored props.
    #[serde(skip_serializing)]
    pub last_modified: Option<DateTime<Utc>>,
    /// `Importance` (missing in stored props means normal).
    #[serde(skip_serializing_if = "Importance::is_normal")]
    pub importance: Importance,
    pub is_meeting: bool,
    pub is_cancelled: bool,
    /// The user is an attendee of a meeting organised by somebody else.
    pub is_received: bool,
    pub meeting_request_sent: bool,
    /// `None` means the Exchange default (requested).
    pub response_requested: Option<bool>,
    pub my_response: Option<ResponseStatus>,
    pub sequence: u32,
    /// `None` means the Exchange default (allowed).
    pub allow_new_time_proposal: Option<bool>,
    /// Modified occurrences of a recurring series (empty for single appointments).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exceptions: Vec<CalendarException>,
    /// Occurrences removed from the series: the `original_start` of each deleted occurrence
    /// (EAS `Exception` with `Deleted`, iCalendar `EXDATE`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub deleted_occurrences: Vec<DateTime<Utc>>,
    /// `PidLidGlobalObjectId` (base64): what meeting requests, updates and responses use to find this
    /// item. Kept when migrating so existing invitations still match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_object_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<PimAttachment>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

props_methods!(CalendarItem);

impl CalendarItem {
    /// The modified occurrence that an edit of one occurrence of this series stands for: `edited` holds the values of
    /// the whole occurrence; what equals the series is not repeated (attendees, categories). Shared by EWS (an
    /// occurrence item) and ActiveSync (a Sync Change with `InstanceId`).
    // The exception keeps
    // the occurrence's own property values and its `OriginalStartTime`.
    pub fn exception_of(&self, edited: &CalendarItem, original: DateTime<Utc>) -> CalendarException {
        let series = self;
        let same_people = |a: &[Attendee], b: &[Attendee]| a.len() == b.len() && a.iter().all(|x| b.iter().any(|y| y.email.eq_ignore_ascii_case(&x.email) && y.kind == x.kind));
        let old = series.exceptions.iter().find(|e| e.original_start == Some(original));
        CalendarException {
            original_start: Some(original),
            start: edited.start,
            end: edited.end,
            all_day: edited.all_day,
            subject: edited.subject.clone(),
            location: edited.location.clone(),
            body: edited.body.clone().filter(|b| series.body.as_ref() != Some(b)),
            busy: edited.busy,
            sensitivity: edited.sensitivity,
            reminder_minutes: edited.reminder_minutes,
            categories: if edited.categories == series.categories { Vec::new() } else { edited.categories.clone() },
            attendees: if same_people(&edited.attendees, &series.attendees) { Vec::new() } else { edited.attendees.clone() },
            attachments: if edited.attachments == series.attachments { Vec::new() } else { edited.attachments.clone() },
            // The occurrence's embedded message keeps its CreationTime and AppointmentReplyTime; saving it again
            // moves LastModifiedTime (only an exception that has one).
            reply_time: old.and_then(|e| e.reply_time),
            created: old.and_then(|e| e.created),
            modified: old.and_then(|e| e.modified).map(|_| Utc::now()),
            extra: old.map(|e| e.extra.clone()).unwrap_or_default(),
        }
    }

    /// EAS `MeetingStatus` bits: 1 meeting, 2 received, 4 cancelled.
    pub fn eas_meeting_status(&self) -> i64 {
        if !self.is_meeting && !self.is_cancelled {
            return 0;
        }
        1 | if self.is_received { 2 } else { 0 } | if self.is_cancelled { 4 } else { 0 }
    }
    pub fn set_eas_meeting_status(&mut self, v: i64) {
        self.is_meeting = v & 1 != 0;
        self.is_received = v & 2 != 0;
        self.is_cancelled = v & 4 != 0;
    }
}
