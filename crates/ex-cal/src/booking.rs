//! The resource booking decision engine (room and equipment mailboxes with `AutomateProcessing = AutoAccept`).
//!
//! A pure port of Exchange's Resource Booking Attendant: the `CalendarConfiguration` defaults, the role query, the
//! evaluation order of a meeting request and the texts of the responses (English; the original localizes them by the
//! message's `PidTagMessageLocaleId`, and falls back to the invariant culture). The caller (the store-side booking
//! worker) supplies the facts that need the mailbox or the directory: the sender's roles, the conflicting items and
//! the working hours; this module decides and writes the response.
//!
//! The older [`crate::busy::BookingPolicy`] is a simplified subset kept for existing callers; new code should use
//! [`evaluate`].

use crate::tz::Zone;
use chrono::{DateTime, Datelike, Duration, NaiveDate, Timelike, Utc, Weekday};
use ex_pim::{Body, CalendarItem, RecurrenceRange, Sensitivity};

/// The calendar processing settings of a mailbox (`Get-CalendarProcessing`), with Exchange's defaults.
// BookingWindowInDays 0..=1080, MaximumDurationInMinutes >= 0, ConflictPercentageAllowed 0..=100,
// MaximumConflictInstances >= 0.
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarConfiguration {
    /// `None`, `AutoUpdate` (default) or `AutoAccept`; only `AutoAccept` makes the booking engine act.
    pub automate_processing: CalendarProcessing,
    pub allow_conflicts: bool,
    pub booking_window_in_days: i32,
    pub maximum_duration_in_minutes: i32,
    pub allow_recurring_meetings: bool,
    pub enforce_scheduling_horizon: bool,
    pub schedule_only_during_work_hours: bool,
    pub conflict_percentage_allowed: i32,
    pub maximum_conflict_instances: i32,
    pub forward_requests_to_delegates: bool,
    pub delete_attachments: bool,
    pub delete_comments: bool,
    pub remove_private_property: bool,
    pub delete_subject: bool,
    pub disable_reminders: bool,
    pub add_organizer_to_subject: bool,
    pub delete_non_calendar_items: bool,
    pub tentative_pending_approval: bool,
    pub enable_response_details: bool,
    pub organizer_info: bool,
    pub request_out_of_policy: Vec<String>,
    pub all_request_out_of_policy: bool,
    pub book_in_policy: Vec<String>,
    pub all_book_in_policy: bool,
    pub request_in_policy: Vec<String>,
    pub all_request_in_policy: bool,
    pub add_additional_response: bool,
    pub additional_response: Option<String>,
    pub remove_old_meeting_messages: bool,
    /// Forced on by the attendant for `AutoAccept` mailboxes whatever is stored.
    pub add_new_requests_tentatively: bool,
    pub process_external_meeting_messages: bool,
    /// Minutes; the Outlook default reminder.
    pub default_reminder_time: i32,
    pub remove_forwarded_meeting_notifications: bool,
    pub skip_processing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalendarProcessing {
    None,
    #[default]
    AutoUpdate,
    AutoAccept,
}

impl Default for CalendarConfiguration {
    fn default() -> Self {
        CalendarConfiguration {
            automate_processing: CalendarProcessing::AutoUpdate,
            allow_conflicts: false,
            booking_window_in_days: 180,
            maximum_duration_in_minutes: 1440,
            allow_recurring_meetings: true,
            enforce_scheduling_horizon: true,
            schedule_only_during_work_hours: false,
            conflict_percentage_allowed: 0,
            maximum_conflict_instances: 0,
            forward_requests_to_delegates: true,
            delete_attachments: true,
            delete_comments: true,
            remove_private_property: true,
            delete_subject: true,
            disable_reminders: true,
            add_organizer_to_subject: true,
            delete_non_calendar_items: true,
            tentative_pending_approval: true,
            enable_response_details: true,
            organizer_info: true,
            request_out_of_policy: vec![],
            all_request_out_of_policy: false,
            book_in_policy: vec![],
            all_book_in_policy: true,
            request_in_policy: vec![],
            all_request_in_policy: false,
            add_additional_response: false,
            additional_response: None,
            remove_old_meeting_messages: true,
            add_new_requests_tentatively: true,
            process_external_meeting_messages: false,
            default_reminder_time: 15,
            remove_forwarded_meeting_notifications: false,
            skip_processing: false,
        }
    }
}

impl CalendarConfiguration {
    /// Range checks of the schema; `Err` names the offending setting.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(0..=1080).contains(&self.booking_window_in_days) {
            return Err("BookingWindowInDays");
        }
        if self.maximum_duration_in_minutes < 0 {
            return Err("MaximumDurationInMinutes");
        }
        if !(0..=100).contains(&self.conflict_percentage_allowed) {
            return Err("ConflictPercentageAllowed");
        }
        if self.maximum_conflict_instances < 0 {
            return Err("MaximumConflictInstances");
        }
        Ok(())
    }
}

/// The strongest policy list a requester is on (declaration order is the order of precedence).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BookingRole {
    NoRole,
    RequestInPolicy,
    BookInPolicy,
    RequestOutOfPolicy,
}

/// What [`query_role`] found for one requester.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleQuery {
    pub role: BookingRole,
    pub request_in_policy: bool,
    pub book_in_policy: bool,
}

/// Roles of one requester: `is_member(list)` tells whether the requester is in (or in a group of) the list.
// The later list wins: RequestOutOfPolicy over BookInPolicy over RequestInPolicy.
pub fn query_role(cfg: &CalendarConfiguration, is_member: &dyn Fn(&[String]) -> bool) -> RoleQuery {
    let mut q = RoleQuery { role: BookingRole::NoRole, request_in_policy: false, book_in_policy: false };
    if cfg.all_request_in_policy || is_member(&cfg.request_in_policy) {
        q.role = BookingRole::RequestInPolicy;
        q.request_in_policy = true;
    }
    if cfg.all_book_in_policy || is_member(&cfg.book_in_policy) {
        q.role = BookingRole::BookInPolicy;
        q.book_in_policy = true;
    }
    if cfg.all_request_out_of_policy || is_member(&cfg.request_out_of_policy) {
        q.role = BookingRole::RequestOutOfPolicy;
    }
    q
}

/// Combines the roles of the message's From (organizer) with those of a different Sender (a delegate): the higher
/// role wins, book-in-policy needs either, request-in-policy needs both.
pub fn combine_roles(from: RoleQuery, sender: Option<RoleQuery>) -> RoleQuery {
    match sender {
        None => from,
        Some(s) => RoleQuery { role: from.role.max(s.role), book_in_policy: from.book_in_policy | s.book_in_policy, request_in_policy: from.request_in_policy & s.request_in_policy },
    }
}

/// What the attendant does with the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Delete the request without a response (external or repair message, unknown sender).
    Delete,
    Accept,
    Decline,
    /// Tentatively accept and, with `ForwardRequestsToDelegates`, forward to the resource delegates.
    Tentative,
}

/// Working hours of the resource: the first working period, in minutes after midnight, and its days.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkingPeriod {
    pub start_minutes: u32,
    pub end_minutes: u32,
    pub days: Vec<Weekday>,
}

/// One conflicting calendar item (an occurrence, for series).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingConflict {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub organizer_display: String,
    pub organizer_smtp: String,
}

/// The facts [`evaluate`] needs about the request.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub item: &'a CalendarItem,
    pub now: DateTime<Utc>,
    /// The time zone of the resource's working hours (its mailbox time zone).
    pub resource_zone: &'a Zone,
    /// Roles of the requester ([`query_role`] + [`combine_roles`]).
    pub roles: RoleQuery,
    /// Items of the resource calendar that conflict with the request: not free, not already over, overlapping an
    /// occurrence until the end of the booking window, ordered by start (see [`sort_conflicts`]).
    pub conflicts: Vec<MeetingConflict>,
    /// The first working period of the resource when `ScheduleOnlyDuringWorkHours` is to be enforced and its
    /// working hours can be read; `None` skips that check.
    pub working_hours: Option<WorkingPeriod>,
    /// Whether every occurrence (or the single meeting) lies inside the working hours; only read when
    /// `working_hours` is `Some`.
    pub inside_working_hours: bool,
    /// The display name of the resource mailbox.
    pub resource_name: String,
}

/// The decision with the response to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Evaluation {
    pub outcome: Outcome,
    pub role: BookingRole,
    pub response: ResponseText,
}

/// A response as the attendant builds it.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponseText {
    kind: Kind,
    ctx: Context,
}

#[derive(Debug, Clone, PartialEq)]
struct Context {
    zone: Zone,
    recurring: bool,
    additional: Option<String>,
    details: bool,
    organizer_info: bool,
    resource_name: String,
    conflicts: Vec<MeetingConflict>,
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    SingleBooked,
    SingleBookedSomeAccepted,
    BookingWindow { days: i32, end: DateTime<Utc> },
    RecurringBooked,
    RecurringEndDate { end: DateTime<Utc> },
    RecurringEndDateWindow { days: i32, end: DateTime<Utc> },
    RecurringNotAllowed,
    TooLong { minutes: i32 },
    RoleNotAllowedOut,
    RoleNotAllowedIn,
    InThePast,
    OutsideWorkingHours(WorkingPeriod),
    SingleAccepted,
    RecurringAccepted { some_booked: bool, last_end: Option<DateTime<Utc>>, window_end: DateTime<Utc> },
    Acknowledgement,
    CorruptWorkingHours,
}

/// The end of the booking window: local midnight after the last allowed day, in the resource's zone.
// Today (resource zone) + days + 1, at midnight.
pub fn end_of_booking_window(now: DateTime<Utc>, zone: &Zone, days: i32) -> DateTime<Utc> {
    let day: NaiveDate = zone.to_local(now).date() + Duration::days(i64::from(days) + 1);
    zone.local_to_utc(day.and_hms_opt(0, 0, 0).unwrap())
}

/// Orders conflicts as the attendant lists them: by start, then organizer name, then address.
pub fn sort_conflicts(c: &mut [MeetingConflict]) {
    c.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| a.organizer_display.cmp(&b.organizer_display)).then_with(|| a.organizer_smtp.cmp(&b.organizer_smtp)));
}

/// Decides on a meeting request for a resource.
// IsRequestInPolicy (recurring, horizon, duration, working hours, conflicts, in this order).
pub fn evaluate(cfg: &CalendarConfiguration, req: &Request<'_>) -> Evaluation {
    let item = req.item;
    let recurring = item.recurrence.is_some();
    let window_end = end_of_booking_window(req.now, req.resource_zone, cfg.booking_window_in_days);
    let ctx = Context {
        zone: Zone::for_item(item),
        recurring,
        additional: cfg.add_additional_response.then(|| cfg.additional_response.clone()).flatten(),
        details: cfg.enable_response_details,
        organizer_info: cfg.organizer_info,
        resource_name: req.resource_name.clone(),
        conflicts: req.conflicts.clone(),
    };
    let role = req.roles.role;
    let done = |outcome: Outcome, kind: Kind| Evaluation { outcome, role, response: ResponseText { kind, ctx: ctx.clone() } };
    if role == BookingRole::NoRole {
        return done(Outcome::Decline, Kind::RoleNotAllowedOut);
    }
    let last = last_occurrence_end(item);
    if recurring {
        if last.is_some_and(|l| l <= req.now) {
            return done(Outcome::Decline, Kind::InThePast);
        }
    } else if item.end.is_some_and(|e| e <= req.now) {
        return done(Outcome::Decline, Kind::InThePast);
    }
    let (in_policy, kind) = in_policy(cfg, req, recurring, last, window_end);
    if in_policy {
        if role == BookingRole::RequestInPolicy || (req.roles.request_in_policy && !req.roles.book_in_policy) {
            return done(Outcome::Tentative, Kind::RoleNotAllowedIn);
        }
        if !req.roles.request_in_policy && !req.roles.book_in_policy {
            return done(Outcome::Decline, Kind::RoleNotAllowedIn);
        }
        return done(Outcome::Accept, kind);
    }
    if role == BookingRole::RequestInPolicy || role == BookingRole::BookInPolicy {
        return done(Outcome::Decline, kind);
    }
    done(Outcome::Tentative, kind)
}

/// The response of a request whose working hours cannot be read (the organizer is warned, nothing is booked).
pub fn corrupt_working_hours_response(item: &CalendarItem) -> ResponseText {
    ResponseText { kind: Kind::CorruptWorkingHours, ctx: Context { zone: Zone::for_item(item), recurring: item.recurrence.is_some(), additional: None, details: true, organizer_info: true, resource_name: String::new(), conflicts: vec![] } }
}

/// End of the last occurrence of a series with an end; `None` for a single meeting or an endless series.
fn last_occurrence_end(item: &CalendarItem) -> Option<DateTime<Utc>> {
    let r = item.recurrence.as_ref()?;
    if matches!(r.range, RecurrenceRange::NoEnd) {
        return None;
    }
    let series = crate::Series::from_item(item).ok()?;
    let start = series.last_start()?;
    let len = item.end? - item.start?;
    Some(start + len)
}

fn in_policy(cfg: &CalendarConfiguration, req: &Request<'_>, recurring: bool, last: Option<DateTime<Utc>>, window_end: DateTime<Utc>) -> (bool, Kind) {
    let item = req.item;
    let days = cfg.booking_window_in_days;
    let (Some(start), Some(end)) = (item.start, item.end) else { return (true, Kind::SingleAccepted) };
    if recurring && !cfg.allow_recurring_meetings {
        return (false, Kind::RecurringNotAllowed);
    }
    if cfg.enforce_scheduling_horizon {
        if recurring {
            match last {
                None => return (false, Kind::RecurringEndDate { end: window_end }),
                Some(l) if l > window_end => return (false, Kind::RecurringEndDateWindow { days, end: window_end }),
                _ => {}
            }
        } else if end > window_end {
            return (false, Kind::BookingWindow { days, end: window_end });
        }
    } else if recurring && start > window_end {
        return (false, Kind::RecurringEndDateWindow { days, end: window_end });
    } else if !recurring && end > window_end {
        return (false, Kind::BookingWindow { days, end: window_end });
    }
    let occurrences = if recurring { crate::series::expand(item, req.now, window_end) } else { vec![] };
    if cfg.maximum_duration_in_minutes > 0 {
        let max = Duration::minutes(i64::from(cfg.maximum_duration_in_minutes));
        let too_long = if recurring { occurrences.iter().any(|o| o.end - o.start > max) } else { end - start > max };
        if too_long {
            return (false, Kind::TooLong { minutes: cfg.maximum_duration_in_minutes });
        }
    }
    if cfg.schedule_only_during_work_hours
        && let Some(wh) = &req.working_hours
        && !req.inside_working_hours
    {
        return (false, Kind::OutsideWorkingHours(wh.clone()));
    }
    let conflicts = req.conflicts.len();
    if !cfg.allow_conflicts && conflicts != 0 {
        if !recurring {
            return (false, Kind::SingleBooked);
        }
        if cfg.conflict_percentage_allowed <= 0 || cfg.maximum_conflict_instances <= 0 || conflicts > cfg.maximum_conflict_instances as usize {
            return (false, Kind::RecurringBooked);
        }
        // An empty occurrence list divides by zero: infinity is never within the allowance.
        let percent = conflicts as f64 / occurrences.len() as f64 * 100.0;
        if percent <= f64::from(cfg.conflict_percentage_allowed) {
            return (true, Kind::RecurringAccepted { some_booked: true, last_end: last, window_end });
        }
        return (false, Kind::RecurringBooked);
    }
    if !recurring {
        (true, Kind::SingleAccepted)
    } else {
        (true, Kind::RecurringAccepted { some_booked: conflicts != 0, last_end: last, window_end })
    }
}

/// True when an accepted series with conflicts (only possible with `ConflictPercentageAllowed` and
/// `MaximumConflictInstances` set) must have its already accepted conflicting occurrences declined again.
pub fn must_decline_conflicting_occurrences(cfg: &CalendarConfiguration, recurring: bool, conflicts: usize) -> bool {
    !cfg.allow_conflicts && recurring && conflicts != 0
}

/// The response for one conflicting occurrence of an accepted series.
pub fn declined_instance_response(base: &ResponseText) -> ResponseText {
    ResponseText { kind: Kind::SingleBookedSomeAccepted, ctx: base.ctx.clone() }
}

/// Changes the attendant makes to the booked calendar item before saving.
pub fn post_process(item: &mut CalendarItem, cfg: &CalendarConfiguration, now: DateTime<Utc>, resource_zone: &Zone) {
    use ex_pim::BusyStatus;
    if item.busy == BusyStatus::Tentative {
        if !cfg.tentative_pending_approval {
            item.busy = BusyStatus::Free;
        }
    } else {
        item.busy = BusyStatus::Busy;
    }
    if cfg.disable_reminders {
        item.reminder_minutes = None;
    }
    if cfg.booking_window_in_days > 0 && !cfg.enforce_scheduling_horizon && item.recurrence.is_some() {
        let last = last_occurrence_end(item);
        let cutoff = end_of_booking_window(now, resource_zone, cfg.booking_window_in_days) - Duration::seconds(1);
        let zone = Zone::for_item(item);
        if last.is_none_or(|l| l > cutoff)
            && let Some(r) = item.recurrence.as_mut()
        {
            let day = zone.to_local(cutoff).date();
            r.range = RecurrenceRange::Until { date: zone.local_to_utc(day.and_hms_opt(0, 0, 0).unwrap()) };
        }
    }
    if cfg.delete_attachments {
        item.attachments.clear();
    }
    if cfg.delete_comments {
        item.body = Some(Body::text(""));
    }
    if cfg.remove_private_property {
        item.sensitivity = Sensitivity::Normal;
    }
    if cfg.delete_subject {
        item.subject.clear();
    }
    if cfg.add_organizer_to_subject {
        let name = item.organizer.as_ref().map(|o| if o.name.is_empty() { o.email.as_str() } else { o.name.as_str() }).unwrap_or("");
        item.subject = format!("{name} {}", item.subject);
    }
}

// ------------------------------------------------------------------------------------------------ texts

const HEAD: &str = r##"<b><font color="#000066" size="3" face="Arial">"##;

fn h(s: &str) -> String {
    format!("{HEAD}{s}</font></b>")
}

fn short_date(zone: &Zone, t: DateTime<Utc>) -> String {
    let d = zone.to_local(t);
    format!("{}/{}/{}", d.month(), d.day(), d.year())
}

fn short_time(minutes: u32) -> String {
    let (h24, m) = (minutes / 60 % 24, minutes % 60);
    let (h12, ap) = (if h24.is_multiple_of(12) { 12 } else { h24 % 12 }, if h24 < 12 { "AM" } else { "PM" });
    format!("{h12}:{m:02} {ap}")
}

fn full_date_time(zone: &Zone, t: DateTime<Utc>) -> String {
    let d = zone.to_local(t);
    let h24 = d.hour();
    let (h12, ap) = (if h24.is_multiple_of(12) { 12 } else { h24 % 12 }, if h24 < 12 { "AM" } else { "PM" });
    format!("{}, {} {}, {} {}:{:02}:{:02} {}", day_name(d.weekday()), month_name(d.month()), d.day(), d.year(), h12, d.minute(), d.second(), ap)
}

fn day_name(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "Monday",
        Weekday::Tue => "Tuesday",
        Weekday::Wed => "Wednesday",
        Weekday::Thu => "Thursday",
        Weekday::Fri => "Friday",
        Weekday::Sat => "Saturday",
        Weekday::Sun => "Sunday",
    }
}

fn month_name(m: u32) -> &'static str {
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"][(m - 1) as usize]
}

impl ResponseText {
    /// The text before the subject of the response ("Accepted: ", "Declined All: "...); empty when the
    /// response carries none.
    pub fn subject_prefix(&self) -> String {
        let c = &self.ctx;
        let declined = || if c.recurring { "Declined All: " } else { "Declined: " }.to_owned();
        match &self.kind {
            Kind::RoleNotAllowedIn | Kind::Acknowledgement | Kind::CorruptWorkingHours => String::new(),
            Kind::SingleBooked | Kind::SingleBookedSomeAccepted | Kind::BookingWindow { .. } => "Declined: ".to_owned(),
            Kind::RecurringBooked | Kind::RecurringEndDate { .. } | Kind::RecurringEndDateWindow { .. } | Kind::RecurringNotAllowed => "Declined All: ".to_owned(),
            Kind::TooLong { .. } | Kind::RoleNotAllowedOut | Kind::InThePast | Kind::OutsideWorkingHours(_) => declined(),
            Kind::SingleAccepted => "Accepted: ".to_owned(),
            Kind::RecurringAccepted { some_booked, last_end, window_end } => {
                let w = *window_end - Duration::seconds(1);
                match last_end {
                    Some(l) if *l <= w => {
                        if *some_booked { "Accepted: ".to_owned() } else { "Accepted All: ".to_owned() }
                    }
                    _ => format!("Accepted through {}: ", self.through_date(*last_end, w)),
                }
            }
        }
    }

    fn through_date(&self, last: Option<DateTime<Utc>>, w: DateTime<Utc>) -> String {
        short_date(&self.ctx.zone, match last {
            Some(l) if l <= w => l,
            _ => w,
        })
    }

    /// The HTML body of the response to the organizer. Empty when the mailbox sends neither response details nor an
    /// additional response.
    // InfoWorker.AssistantsClientResources.
    pub fn body(&self) -> String {
        let z = &self.ctx.zone;
        let tbl = |intro: &str| self.conflict_table(intro);
        match &self.kind {
            Kind::SingleBooked => self.respond(&(h("Your request was declined because there are conflicts.") + &tbl("<p>The conflicts are:</p>")), true),
            Kind::SingleBookedSomeAccepted => self.respond(&(h("This instance was declined because there are conflicts.") + &tbl("<p>The conflicts are:</p>")), true),
            Kind::BookingWindow { days, end } => self.respond(&format!("{}<p>This resource can only be scheduled up to {days} days in advance. The end time should fall before {}.</p>", h("Your meeting request was declined."), short_date(z, *end)), true),
            Kind::RecurringBooked => self.respond(&(h("Your meeting request was declined because there are conflicts.") + &tbl("<p>The following meetings conflict with some instances of your repeating meeting:</p>")), true),
            Kind::RecurringEndDate { end } => self.respond(&format!("{}<p> It didn't specify an end date. The end date must be before {}.</p>", h("Your meeting request was declined."), short_date(z, *end)), true),
            Kind::RecurringEndDateWindow { days, end } => self.respond(&format!("{}<p> The end date of this series of repeating meetings is too far in the future. This resource can only be scheduled up to {days} days in advance. The end date must be before {}.</p>", h("Your meeting request was declined."), short_date(z, *end)), true),
            Kind::RecurringNotAllowed => self.respond(&format!("{}<p>This resource doesn't accept repeating meetings.</p>", h("Your meeting request was declined.")), true),
            Kind::TooLong { minutes } => self.respond(&format!("{}<p>This resource doesn't accept meetings longer than {minutes} minutes.</p>", h("Your meeting request was declined.")), false),
            Kind::RoleNotAllowedOut | Kind::RoleNotAllowedIn => self.respond(&format!("{}<p>You don't have permission to book this resource.</p>", h("Your meeting request was declined.")), false),
            Kind::InThePast => self.respond(&format!("{}<p>The invitation was declined because it occurred in the past.</p>", h("Your meeting request was declined.")), false),
            Kind::OutsideWorkingHours(wh) => self.respond(&format!("{}<p>This resource can only be scheduled during the working hours of {} to {}{}.</p>", h("Your meeting request was declined"), short_time(wh.start_minutes), short_time(wh.end_minutes), days_phrase(&wh.days)), true),
            Kind::SingleAccepted => self.respond(&h("Your request was accepted."), false),
            Kind::RecurringAccepted { some_booked, last_end, window_end } => {
                let w = *window_end - Duration::seconds(1);
                let mut s = format!("{}<p>Your request was accepted through {}.</p>", h("Your request was accepted."), self.through_date(*last_end, w));
                if *some_booked {
                    s += &tbl("<p>However, the following instances conflict:</p>");
                }
                self.respond(&s, true)
            }
            Kind::Acknowledgement => self.respond(&h("Your request was received and is pending approval."), false),
            Kind::CorruptWorkingHours => "The working hours for the resource couldn't be determined. Please contact the resource administrator to fix the problem.".to_owned(),
        }
    }

    /// The body of the copy forwarded to the resource delegates.
    pub fn delegate_body(&self) -> String {
        let z = &self.ctx.zone;
        let out = |main: &str| self.delegate_response(main, false);
        let inp = |main: &str| self.delegate_response(main, true);
        match &self.kind {
            Kind::CorruptWorkingHours => String::new(),
            Kind::SingleBooked | Kind::SingleBookedSomeAccepted | Kind::RecurringBooked => out("<p>This request was forwarded to you for approval because it conflicts with other meetings. </p>"),
            Kind::BookingWindow { end, .. } | Kind::RecurringEndDate { end } | Kind::RecurringEndDateWindow { end, .. } => out(&format!("<p>This request was forwarded to you for approval because the end date is after {}.</p>", short_date(z, *end))),
            Kind::RecurringNotAllowed => out("<p>This request was forwarded to you for approval because repeating meetings aren't allowed for this resource.</p>"),
            Kind::TooLong { minutes } => out(&format!("<p>This request was forwarded to you for approval because requests for this resource are not allowed for meetings longer than {minutes} minutes.</p>")),
            Kind::RoleNotAllowedOut | Kind::Acknowledgement => out("<p>This request was forwarded to you for approval because the organizer doesn't have permission to book this resource.</p>"),
            Kind::RoleNotAllowedIn | Kind::SingleAccepted | Kind::RecurringAccepted { .. } => inp("<p>This request was forwarded to you for approval because the organizer doesn't have permission to book this resource.</p>"),
            Kind::InThePast => out(&format!("{}<p>The invitation was declined because it occurred in the past.</p>", h("Your meeting request was declined."))),
            Kind::OutsideWorkingHours(wh) => {
                let inner = format!("{}<p>This resource can only be scheduled during the working hours of {} to {}{}.</p>", h("Your meeting request was declined"), short_time(wh.start_minutes), short_time(wh.end_minutes), days_phrase(&wh.days));
                out(&format!("<p>This request was forwarded to you for approval because it did not occur during the resource's working hours. The working hours are {inner}.</p>"))
            }
        }
    }

    /// The response sent with a tentative acceptance: it only acknowledges the request.
    pub fn acknowledgement(&self) -> ResponseText {
        ResponseText { kind: Kind::Acknowledgement, ctx: self.ctx.clone() }
    }

    fn respond(&self, main: &str, with_zone: bool) -> String {
        let c = &self.ctx;
        let mut s = String::new();
        if c.additional.as_deref().is_some_and(|a| !a.is_empty()) || c.details {
            s += HEADER;
            if c.details {
                s += main;
                if with_zone {
                    s += &format!(r##"<font size="2" color="#808080" face="Tahoma">All times listed are in the following time zone:&nbsp;{}</font>"##, self.ctx.zone.windows_name().unwrap_or_else(|| self.ctx.zone.name()));
                }
            }
            s += &self.footer();
        }
        s
    }

    fn delegate_response(&self, main: &str, in_policy: bool) -> String {
        let mut s = String::from(HEADER);
        s += if in_policy {
            r##"<p><b><font color="#000066" size="3" face="Arial">This in-policy resource request was forwarded to you for your approval.</font></b></p>"##
        } else {
            r##"<p><b><font color="#000066" size="3" face="Arial">This out-of-policy resource request was forwarded to you for your approval.</font></b></p>"##
        };
        s += main;
        if !self.ctx.conflicts.is_empty() {
            s += &format!("<p>Before you approve the request, please verify that there are no conflicts on the calendar for {}.</p>", self.ctx.resource_name);
            s += &self.conflict_table("<p>At the time this request was received, the following meetings conflicted with this request:</p>");
        }
        s + &self.footer()
    }

    fn footer(&self) -> String {
        let mut s = String::from("<HR/>");
        if let Some(a) = self.ctx.additional.as_deref().filter(|a| !a.is_empty()) {
            s += a;
            s += "<HR/>";
        }
        s + r##"<font color="#808080" size="1" face="Arial">Sent by Microsoft Exchange Server</font></body></html>"##
    }

    fn conflict_table(&self, intro: &str) -> String {
        let c = &self.ctx;
        let mut s = String::from(intro);
        let label = if c.organizer_info { "Organizer and Time of Conflicting Meeting" } else { "Time of Conflicting Meeting" };
        s += &format!(r##"<table border="0" cellpadding="2"><tr><td width="29">&nbsp;</td><td><b><font size="2" color="#808080" face="Tahoma">{label}</font></b></td></tr>"##);
        for m in &c.conflicts {
            s += r##"<tr><td width="29">&nbsp;</td><td><font size="2" color="#000000" face="Tahoma">"##;
            if c.organizer_info {
                s += &format!(r##"<a href="mailto:{}">{}</a>&nbsp;-&nbsp;"##, m.organizer_smtp, m.organizer_display);
            }
            s += &format!("{} to {}</font></td></tr>", full_date_time(&c.zone, m.start), full_date_time(&c.zone, m.end));
        }
        s + "</table><br/>"
    }
}

const HEADER: &str = r##"<html><head></head><body><font size="2" color="#000000" face="Tahoma">"##;

/// " on Monday, Tuesday and Friday" (or empty) for the working days of the resource.
fn days_phrase(days: &[Weekday]) -> String {
    let order = [Weekday::Sun, Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri, Weekday::Sat];
    let names: Vec<&str> = order.iter().filter(|d| days.contains(d)).map(|d| day_name(*d)).collect();
    let Some(first) = names.first() else { return String::new() };
    let mut s = format!(" on {first}");
    if names.len() > 1 {
        for n in &names[1..names.len() - 1] {
            s = format!("{s}, {n}");
        }
        s = format!("{s} and {}", names[names.len() - 1]);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use ex_pim::{BusyStatus, Person, Recurrence, RecurrencePattern};

    fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
    }
    fn meeting(start: DateTime<Utc>, mins: i64) -> CalendarItem {
        CalendarItem { uid: "m".into(), subject: "Sync".into(), start: Some(start), end: Some(start + Duration::minutes(mins)), organizer: Some(Person { name: "Alice".into(), email: "alice@x".into() }), timezone: Some("UTC".into()), ..Default::default() }
    }
    fn weekly(start: DateTime<Utc>, mins: i64, range: RecurrenceRange) -> CalendarItem {
        CalendarItem { recurrence: Some(Recurrence { pattern: RecurrencePattern::Weekly { days: vec![ex_pim::Weekday::Monday] }, interval: 1, range, first_day_of_week: None }), ..meeting(start, mins) }
    }
    fn book_in() -> RoleQuery {
        RoleQuery { role: BookingRole::BookInPolicy, request_in_policy: false, book_in_policy: true }
    }
    fn request<'a>(item: &'a CalendarItem, zone: &'a Zone, roles: RoleQuery, conflicts: Vec<MeetingConflict>) -> Request<'a> {
        Request { item, now: utc(2026, 12, 1, 8, 0), resource_zone: zone, roles, conflicts, working_hours: None, inside_working_hours: true, resource_name: "Room 1".into() }
    }
    fn conflict(start: DateTime<Utc>) -> MeetingConflict {
        MeetingConflict { start, end: start + Duration::hours(1), organizer_display: "Bob".into(), organizer_smtp: "bob@x".into() }
    }

    #[test]
    fn defaults_are_the_schema_defaults() {
        let c = CalendarConfiguration::default();
        assert_eq!((c.booking_window_in_days, c.maximum_duration_in_minutes, c.conflict_percentage_allowed, c.maximum_conflict_instances, c.default_reminder_time), (180, 1440, 0, 0, 15));
        assert!(!c.allow_conflicts && c.allow_recurring_meetings && c.enforce_scheduling_horizon && !c.schedule_only_during_work_hours);
        assert!(c.forward_requests_to_delegates && c.delete_attachments && c.delete_comments && c.remove_private_property && c.delete_subject);
        assert!(c.disable_reminders && c.add_organizer_to_subject && c.delete_non_calendar_items && c.tentative_pending_approval);
        assert!(c.enable_response_details && c.organizer_info && c.remove_old_meeting_messages && c.add_new_requests_tentatively);
        assert!(c.all_book_in_policy && !c.all_request_in_policy && !c.all_request_out_of_policy && !c.add_additional_response);
        assert!(!c.process_external_meeting_messages && !c.remove_forwarded_meeting_notifications);
        assert_eq!(c.automate_processing, CalendarProcessing::AutoUpdate);
        assert!(c.validate().is_ok());
        assert_eq!(CalendarConfiguration { booking_window_in_days: 1081, ..Default::default() }.validate(), Err("BookingWindowInDays"));
        assert_eq!(CalendarConfiguration { conflict_percentage_allowed: 101, ..Default::default() }.validate(), Err("ConflictPercentageAllowed"));
    }

    #[test]
    fn role_precedence_and_combination() {
        let cfg = CalendarConfiguration { all_book_in_policy: false, request_in_policy: vec!["a".into()], book_in_policy: vec!["b".into()], request_out_of_policy: vec!["c".into()], ..Default::default() };
        let who = |name: &'static str| move |l: &[String]| l.iter().any(|x| x == name);
        assert_eq!(query_role(&cfg, &who("a")).role, BookingRole::RequestInPolicy);
        assert_eq!(query_role(&cfg, &who("b")).role, BookingRole::BookInPolicy);
        assert_eq!(query_role(&cfg, &who("c")).role, BookingRole::RequestOutOfPolicy);
        assert_eq!(query_role(&cfg, &who("zz")).role, BookingRole::NoRole);
        // A member of two lists gets the later role but keeps both flags.
        let both = query_role(&cfg, &|l: &[String]| l == ["a".to_string()] || l == ["b".to_string()]);
        assert_eq!((both.role, both.request_in_policy, both.book_in_policy), (BookingRole::BookInPolicy, true, true));
        let a = query_role(&cfg, &who("a"));
        let b = query_role(&cfg, &who("b"));
        let c = combine_roles(a, Some(b));
        assert_eq!((c.role, c.request_in_policy, c.book_in_policy), (BookingRole::BookInPolicy, false, true));
    }

    #[test]
    fn single_meeting_decisions() {
        let cfg = CalendarConfiguration::default();
        let zone = Zone::utc();
        let ok = meeting(utc(2026, 12, 7, 9, 0), 60);
        let e = evaluate(&cfg, &request(&ok, &zone, book_in(), vec![]));
        assert_eq!((e.outcome, e.response.subject_prefix().as_str()), (Outcome::Accept, "Accepted: "));
        assert!(e.response.body().contains("Your request was accepted."));
        // No role.
        let none = RoleQuery { role: BookingRole::NoRole, request_in_policy: false, book_in_policy: false };
        let e = evaluate(&cfg, &request(&ok, &zone, none, vec![]));
        assert_eq!((e.outcome, e.response.subject_prefix().as_str()), (Outcome::Decline, "Declined: "));
        assert!(e.response.body().contains("You don't have permission to book this resource."));
        // In the past.
        let past = meeting(utc(2026, 11, 30, 9, 0), 60);
        let e = evaluate(&cfg, &request(&past, &zone, book_in(), vec![]));
        assert_eq!(e.outcome, Outcome::Decline);
        assert!(e.response.body().contains("occurred in the past"));
        // Conflict.
        let e = evaluate(&cfg, &request(&ok, &zone, book_in(), vec![conflict(utc(2026, 12, 7, 9, 30))]));
        assert_eq!(e.outcome, Outcome::Decline);
        let body = e.response.body();
        assert!(body.contains("Your request was declined because there are conflicts.") && body.contains("Organizer and Time of Conflicting Meeting"), "{body}");
        assert!(body.contains(r#"<a href="mailto:bob@x">Bob</a>&nbsp;-&nbsp;Monday, December 7, 2026 9:30:00 AM to Monday, December 7, 2026 10:30:00 AM"#), "{body}");
        // Too long: the default is 1440 minutes.
        let long = meeting(utc(2026, 12, 7, 9, 0), 1441);
        let e = evaluate(&cfg, &request(&long, &zone, book_in(), vec![]));
        assert!(e.response.body().contains("longer than 1440 minutes"));
        assert_eq!(e.outcome, Outcome::Decline);
        // Outside the booking window: 2026-12-01 + 180 days + 1 = 2027-05-31 00:00.
        let far = meeting(utc(2027, 5, 30, 23, 30), 30);
        assert_eq!(evaluate(&cfg, &request(&far, &zone, book_in(), vec![])).outcome, Outcome::Accept);
        let far = meeting(utc(2027, 5, 30, 23, 30), 31);
        let e = evaluate(&cfg, &request(&far, &zone, book_in(), vec![]));
        assert_eq!(e.outcome, Outcome::Decline);
        assert!(e.response.body().contains("up to 180 days in advance. The end time should fall before 5/31/2027."), "{}", e.response.body());
    }

    #[test]
    fn role_dependent_results() {
        let cfg = CalendarConfiguration::default();
        let zone = Zone::utc();
        let ok = meeting(utc(2026, 12, 7, 9, 0), 60);
        // RequestInPolicy: in policy requests wait for the delegate.
        let rip = RoleQuery { role: BookingRole::RequestInPolicy, request_in_policy: true, book_in_policy: false };
        let e = evaluate(&cfg, &request(&ok, &zone, rip, vec![]));
        assert_eq!((e.outcome, e.response.subject_prefix().as_str()), (Outcome::Tentative, ""));
        assert!(e.response.acknowledgement().body().contains("pending approval"));
        assert!(e.response.delegate_body().contains("This in-policy resource request was forwarded to you for your approval."));
        // Out of policy: BookInPolicy declines, RequestOutOfPolicy waits for the delegate.
        let long = meeting(utc(2026, 12, 7, 9, 0), 2000);
        assert_eq!(evaluate(&cfg, &request(&long, &zone, book_in(), vec![])).outcome, Outcome::Decline);
        let oop = RoleQuery { role: BookingRole::RequestOutOfPolicy, request_in_policy: false, book_in_policy: false };
        let e = evaluate(&cfg, &request(&long, &zone, oop, vec![]));
        assert_eq!(e.outcome, Outcome::Tentative);
        assert!(e.response.delegate_body().contains("This out-of-policy resource request was forwarded to you for your approval."));
        assert!(e.response.delegate_body().contains("not allowed for meetings longer than 1440 minutes"));
        // In policy without any request/book flag (RequestOutOfPolicy only): declined without a prefix.
        let e = evaluate(&cfg, &request(&ok, &zone, oop, vec![]));
        assert_eq!((e.outcome, e.response.subject_prefix().as_str()), (Outcome::Decline, ""));
    }

    #[test]
    fn series_rules() {
        let zone = Zone::utc();
        let cfg = CalendarConfiguration::default();
        let ends = weekly(utc(2026, 12, 7, 9, 0), 60, RecurrenceRange::Count { occurrences: 4 });
        let e = evaluate(&cfg, &request(&ends, &zone, book_in(), vec![]));
        assert_eq!((e.outcome, e.response.subject_prefix().as_str()), (Outcome::Accept, "Accepted All: "));
        assert!(e.response.body().contains("Your request was accepted through 12/28/2026."), "{}", e.response.body());
        // Endless series: declined while the horizon is enforced.
        let endless = weekly(utc(2026, 12, 7, 9, 0), 60, RecurrenceRange::NoEnd);
        let e = evaluate(&cfg, &request(&endless, &zone, book_in(), vec![]));
        assert_eq!((e.outcome, e.response.subject_prefix().as_str()), (Outcome::Decline, "Declined All: "));
        assert!(e.response.body().contains("It didn't specify an end date. The end date must be before 5/31/2027."));
        // ... and accepted through the window end otherwise.
        let loose = CalendarConfiguration { enforce_scheduling_horizon: false, ..Default::default() };
        let e = evaluate(&loose, &request(&endless, &zone, book_in(), vec![]));
        assert_eq!((e.outcome, e.response.subject_prefix().as_str()), (Outcome::Accept, "Accepted through 5/30/2027: "));
        // Series ending after the window.
        let long = weekly(utc(2026, 12, 7, 9, 0), 60, RecurrenceRange::Count { occurrences: 60 });
        let e = evaluate(&cfg, &request(&long, &zone, book_in(), vec![]));
        assert!(e.response.body().contains("too far in the future"));
        // Not allowed at all.
        let no = CalendarConfiguration { allow_recurring_meetings: false, ..Default::default() };
        let e = evaluate(&no, &request(&ends, &zone, book_in(), vec![]));
        assert!(e.response.body().contains("This resource doesn't accept repeating meetings."));
        assert_eq!(e.response.subject_prefix(), "Declined All: ");
        // A series that is over.
        let mut old = ends.clone();
        old.start = Some(utc(2026, 10, 5, 9, 0));
        old.end = Some(utc(2026, 10, 5, 10, 0));
        assert!(evaluate(&cfg, &request(&old, &zone, book_in(), vec![])).response.body().contains("occurred in the past"));
    }

    #[test]
    fn series_conflict_allowance() {
        let zone = Zone::utc();
        let series = weekly(utc(2026, 12, 7, 9, 0), 60, RecurrenceRange::Count { occurrences: 10 });
        let two = vec![conflict(utc(2026, 12, 14, 9, 0)), conflict(utc(2026, 12, 21, 9, 0))];
        // Defaults: any conflict declines the whole series.
        let e = evaluate(&CalendarConfiguration::default(), &request(&series, &zone, book_in(), two.clone()));
        assert_eq!((e.outcome, e.response.subject_prefix().as_str()), (Outcome::Decline, "Declined All: "));
        assert!(e.response.body().contains("Your meeting request was declined because there are conflicts."));
        // 2 of 10 = 20 percent.
        let ok = CalendarConfiguration { conflict_percentage_allowed: 20, maximum_conflict_instances: 2, ..Default::default() };
        let e = evaluate(&ok, &request(&series, &zone, book_in(), two.clone()));
        assert_eq!((e.outcome, e.response.subject_prefix().as_str()), (Outcome::Accept, "Accepted: "));
        assert!(e.response.body().contains("However, the following instances conflict:"));
        assert!(must_decline_conflicting_occurrences(&ok, true, 2));
        let few = CalendarConfiguration { conflict_percentage_allowed: 19, maximum_conflict_instances: 2, ..Default::default() };
        assert_eq!(evaluate(&few, &request(&series, &zone, book_in(), two.clone())).outcome, Outcome::Decline);
        let cap = CalendarConfiguration { conflict_percentage_allowed: 100, maximum_conflict_instances: 1, ..Default::default() };
        assert_eq!(evaluate(&cap, &request(&series, &zone, book_in(), two.clone())).outcome, Outcome::Decline);
        // AllowConflicts accepts without limits (and without declining the conflicting instances).
        let any = CalendarConfiguration { allow_conflicts: true, ..Default::default() };
        assert_eq!(evaluate(&any, &request(&series, &zone, book_in(), two)).outcome, Outcome::Accept);
        assert!(!must_decline_conflicting_occurrences(&any, true, 2));
        assert!(declined_instance_response(&evaluate(&ok, &request(&series, &zone, book_in(), vec![])).response).body().contains("This instance was declined because there are conflicts."));
    }

    #[test]
    fn working_hours_text() {
        let zone = Zone::utc();
        let cfg = CalendarConfiguration { schedule_only_during_work_hours: true, ..Default::default() };
        let item = meeting(utc(2026, 12, 7, 20, 0), 60);
        let mut r = request(&item, &zone, book_in(), vec![]);
        r.working_hours = Some(WorkingPeriod { start_minutes: 8 * 60, end_minutes: 17 * 60, days: vec![Weekday::Mon, Weekday::Tue, Weekday::Wed, Weekday::Thu, Weekday::Fri] });
        r.inside_working_hours = false;
        let e = evaluate(&cfg, &r);
        assert_eq!(e.outcome, Outcome::Decline);
        assert!(e.response.body().contains("working hours of 8:00 AM to 5:00 PM on Monday, Tuesday, Wednesday, Thursday and Friday."), "{}", e.response.body());
        r.inside_working_hours = true;
        assert_eq!(evaluate(&cfg, &r).outcome, Outcome::Accept);
    }

    #[test]
    fn body_depends_on_response_details_and_additional_text() {
        let zone = Zone::utc();
        let item = meeting(utc(2026, 12, 7, 9, 0), 60);
        let quiet = CalendarConfiguration { enable_response_details: false, ..Default::default() };
        assert_eq!(evaluate(&quiet, &request(&item, &zone, book_in(), vec![])).response.body(), "");
        let extra = CalendarConfiguration { enable_response_details: false, add_additional_response: true, additional_response: Some("Hello".into()), ..Default::default() };
        let b = evaluate(&extra, &request(&item, &zone, book_in(), vec![])).response.body();
        assert_eq!(b, r##"<html><head></head><body><font size="2" color="#000000" face="Tahoma"><HR/>Hello<HR/><font color="#808080" size="1" face="Arial">Sent by Microsoft Exchange Server</font></body></html>"##);
        let full = evaluate(&CalendarConfiguration::default(), &request(&item, &zone, book_in(), vec![])).response.body();
        assert!(full.starts_with("<html><head></head><body>") && full.ends_with("</body></html>"));
    }

    #[test]
    fn post_process_applies_the_privacy_settings() {
        let zone = Zone::utc();
        let now = utc(2026, 12, 1, 8, 0);
        let mut item = meeting(utc(2026, 12, 7, 9, 0), 60);
        item.busy = BusyStatus::Tentative;
        item.sensitivity = Sensitivity::Private;
        item.reminder_minutes = Some(15);
        item.body = Some(Body::text("secret"));
        post_process(&mut item, &CalendarConfiguration::default(), now, &zone);
        assert_eq!(item.busy, BusyStatus::Tentative, "TentativePendingApproval keeps tentative");
        assert_eq!((item.sensitivity, item.reminder_minutes, item.subject.as_str()), (Sensitivity::Normal, None, "Alice "));
        assert_eq!(item.body.as_ref().unwrap().text, "");
        let mut item = meeting(utc(2026, 12, 7, 9, 0), 60);
        item.busy = BusyStatus::Tentative;
        post_process(&mut item, &CalendarConfiguration { tentative_pending_approval: false, delete_subject: false, add_organizer_to_subject: false, ..Default::default() }, now, &zone);
        assert_eq!((item.busy, item.subject.as_str()), (BusyStatus::Free, "Sync"));
        let mut item = meeting(utc(2026, 12, 7, 9, 0), 60);
        item.busy = BusyStatus::OutOfOffice;
        post_process(&mut item, &CalendarConfiguration::default(), now, &zone);
        assert_eq!(item.busy, BusyStatus::Busy);
        // An endless series is cut at the booking window when the horizon is not enforced.
        let mut s = weekly(utc(2026, 12, 7, 9, 0), 60, RecurrenceRange::NoEnd);
        post_process(&mut s, &CalendarConfiguration { enforce_scheduling_horizon: false, ..Default::default() }, now, &zone);
        assert!(matches!(s.recurrence.as_ref().unwrap().range, RecurrenceRange::Until { date } if date == utc(2027, 5, 30, 0, 0)));
    }

    #[test]
    fn window_end_and_conflict_order() {
        let berlin = Zone::iana("Europe/Berlin").unwrap();
        // 2026-12-01 23:30 UTC is already 12-02 in Berlin: window = 12-02 + 1 day at 00:00 Berlin.
        assert_eq!(end_of_booking_window(utc(2026, 12, 1, 23, 30), &berlin, 0), utc(2026, 12, 2, 23, 0));
        let mut c = vec![conflict(utc(2026, 12, 8, 9, 0)), MeetingConflict { organizer_display: "Al".into(), ..conflict(utc(2026, 12, 7, 9, 0)) }, conflict(utc(2026, 12, 7, 9, 0))];
        sort_conflicts(&mut c);
        assert_eq!((c[0].organizer_display.as_str(), c[1].organizer_display.as_str(), c[2].start), ("Al", "Bob", utc(2026, 12, 8, 9, 0)));
    }

    #[test]
    fn corrupt_working_hours_warning() {
        let r = corrupt_working_hours_response(&meeting(utc(2026, 12, 7, 9, 0), 60));
        assert_eq!(r.subject_prefix(), "");
        assert!(r.body().starts_with("The working hours for the resource couldn't be determined."));
    }
}
