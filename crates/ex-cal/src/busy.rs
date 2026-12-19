//! Free/busy and conflict detection (the engine of room and equipment booking).

use crate::series::{Occurrence, expand, expand_limited, occurrence_busy};
use chrono::{DateTime, Duration, Utc};
use ex_pim::{BusyStatus, CalendarItem, ResponseStatus};

/// Which items count for free/busy.
#[derive(Debug, Clone)]
pub struct BusyOptions {
    /// Include items marked free (default off: free items do not make anybody busy).
    pub include_free: bool,
    /// Skip meetings the user declined (default on).
    pub skip_declined: bool,
    /// Skip cancelled meetings (default on).
    pub skip_cancelled: bool,
}

impl Default for BusyOptions {
    fn default() -> Self {
        BusyOptions { include_free: false, skip_declined: true, skip_cancelled: true }
    }
}

/// One busy period of one item (occurrence).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusyInterval {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub status: BusyStatus,
    /// Index of the item in the slice given to [`busy_intervals`].
    pub item: usize,
    pub uid: String,
    pub original_start: DateTime<Utc>,
    pub all_day: bool,
}

fn counts(c: &CalendarItem, o: &BusyOptions) -> bool {
    if o.skip_cancelled && c.is_cancelled {
        return false;
    }
    if o.skip_declined && c.my_response == Some(ResponseStatus::Declined) {
        return false;
    }
    true
}

/// Busy periods of `items` inside `[from, to)`, sorted by start. Recurring items are expanded in their zone
/// (only the window is generated); modified occurrences use their own busy status.
pub fn busy_intervals(items: &[CalendarItem], from: DateTime<Utc>, to: DateTime<Utc>, opts: &BusyOptions) -> Vec<BusyInterval> {
    let mut out = vec![];
    for (i, c) in items.iter().enumerate() {
        if !counts(c, opts) {
            continue;
        }
        for o in expand(c, from, to) {
            let status = occurrence_busy(c, &o);
            if status == BusyStatus::Free && !opts.include_free {
                continue;
            }
            out.push(BusyInterval { start: o.start, end: o.end, status, item: i, uid: c.uid.clone(), original_start: o.original_start, all_day: o.all_day });
        }
    }
    out.sort_by_key(|b| (b.start, b.end));
    out
}

/// Precedence when periods overlap: out of office, then busy, then tentative, then working elsewhere, then free.
fn rank(s: BusyStatus) -> u8 {
    match s {
        BusyStatus::OutOfOffice => 4,
        BusyStatus::Busy => 3,
        BusyStatus::Tentative => 2,
        BusyStatus::WorkingElsewhere => 1,
        BusyStatus::Free => 0,
    }
}

/// A block of the merged free/busy view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub status: BusyStatus,
}

/// Merges overlapping periods into non-overlapping blocks; where periods overlap the stronger status wins.
/// Adjacent blocks of the same status are joined.
pub fn merge(intervals: &[BusyInterval]) -> Vec<Block> {
    let mut cuts: Vec<DateTime<Utc>> = intervals.iter().flat_map(|b| [b.start, b.end]).collect();
    cuts.sort();
    cuts.dedup();
    let mut out: Vec<Block> = vec![];
    for w in cuts.windows(2) {
        let (s, e) = (w[0], w[1]);
        let best = intervals.iter().filter(|b| b.start < e && b.end > s).map(|b| b.status).max_by_key(|s| rank(*s));
        let Some(status) = best else { continue };
        match out.last_mut() {
            Some(l) if l.end == s && l.status == status => l.end = e,
            _ => out.push(Block { start: s, end: e, status }),
        }
    }
    out
}

/// The `MergedFreeBusy` string of EWS `GetUserAvailability`: one digit per `slot_minutes` slot from `from`
/// (0 free, 1 tentative, 2 busy, 3 out of office). A slot is as busy as the strongest block touching it.
// The interval itself is 5..=1440 minutes
// ([`valid_merged_interval`]); callers reject others like the EWS request validation does.
pub fn merged_free_busy(blocks: &[Block], from: DateTime<Utc>, to: DateTime<Utc>, slot_minutes: u32) -> String {
    let step = Duration::minutes(i64::from(slot_minutes.max(1)));
    let mut s = String::new();
    let mut t = from;
    while t < to {
        let e = t + step;
        let best = blocks.iter().filter(|b| b.start < e && b.end > t).map(|b| b.status).max_by_key(|s| rank(*s));
        s.push(match best {
            Some(BusyStatus::OutOfOffice) => '3',
            Some(BusyStatus::Busy) => '2',
            Some(BusyStatus::Tentative) => '1',
            _ => '0',
        });
        t = e;
    }
    s
}

/// The `MergedFreeBusyIntervalInMinutes` EWS accepts.
pub fn valid_merged_interval(minutes: u32) -> bool {
    (5..=1440).contains(&minutes)
}

/// Whether `[start, end)` is free of busy periods that block (busy, out of office, and tentative if
/// `tentative_blocks`).
pub fn is_free(blocks: &[Block], start: DateTime<Utc>, end: DateTime<Utc>, tentative_blocks: bool) -> bool {
    !blocks.iter().any(|b| b.start < end && b.end > start && blocks_time(b.status, tentative_blocks))
}

fn blocks_time(s: BusyStatus, tentative_blocks: bool) -> bool {
    match s {
        BusyStatus::Busy | BusyStatus::OutOfOffice => true,
        BusyStatus::Tentative => tentative_blocks,
        BusyStatus::Free | BusyStatus::WorkingElsewhere => false,
    }
}

// ---------------------------------------------------------------------------------------------- conflicts

#[derive(Debug, Clone)]
pub struct ConflictOptions {
    /// Tentative items block the resource (yes).
    pub tentative_blocks: bool,
    /// Check occurrences starting before this instant; limits infinite series. `None`: one year after the
    /// first occurrence.
    pub horizon: Option<DateTime<Utc>>,
    /// Never check more occurrences than this (default 1000).
    pub max_occurrences: usize,
    /// Setup / teardown time kept free around every occurrence.
    pub buffer_before: Duration,
    pub buffer_after: Duration,
}

impl Default for ConflictOptions {
    fn default() -> Self {
        ConflictOptions { tentative_blocks: true, horizon: None, max_occurrences: 1000, buffer_before: Duration::zero(), buffer_after: Duration::zero() }
    }
}

/// An existing booking an occurrence collides with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictWith {
    pub uid: String,
    pub subject: String,
    pub organizer: Option<String>,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub status: BusyStatus,
}

/// A proposed occurrence that collides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub occurrence: Occurrence,
    pub with: Vec<ConflictWith>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ConflictReport {
    /// Occurrences of the proposal that were checked.
    pub checked: usize,
    pub conflicts: Vec<Conflict>,
    /// The proposal has more occurrences than were checked (horizon or cap reached).
    pub truncated: bool,
    pub recurring: bool,
}

impl ConflictReport {
    pub fn conflict_count(&self) -> usize {
        self.conflicts.len()
    }
    /// Percentage (0..=100) of the checked occurrences that conflict.
    pub fn percent(&self) -> f64 {
        if self.checked == 0 { 0.0 } else { self.conflicts.len() as f64 * 100.0 / self.checked as f64 }
    }
}

/// Checks a proposed (possibly recurring) meeting against existing items and reports which occurrences
/// conflict and with what. Items with the proposal's UID (an update of the same booking), cancelled items and
/// declined ones are ignored.
pub fn check_conflicts(proposed: &CalendarItem, existing: &[CalendarItem], opts: &ConflictOptions) -> ConflictReport {
    let Some(first) = proposed.start else { return ConflictReport::default() };
    let recurring = proposed.recurrence.is_some();
    let horizon = opts.horizon.unwrap_or_else(|| first + Duration::days(366));
    let occs = expand_limited(proposed, first - Duration::days(1), horizon.max(first + Duration::seconds(1)), opts.max_occurrences.saturating_add(1));
    let truncated = occs.len() > opts.max_occurrences;
    let occs: Vec<Occurrence> = occs.into_iter().take(opts.max_occurrences).collect();
    let mut report = ConflictReport { checked: occs.len(), conflicts: vec![], truncated, recurring };
    let (Some(lo), Some(hi)) = (occs.iter().map(|o| o.start).min(), occs.iter().map(|o| o.end).max()) else { return report };
    let others: Vec<(usize, &CalendarItem)> = existing
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            let same = (!proposed.uid.is_empty() && c.uid == proposed.uid) || (proposed.global_object_id.is_some() && c.global_object_id == proposed.global_object_id);
            !same
        })
        .collect();
    let owned: Vec<CalendarItem> = others.iter().map(|(_, c)| (*c).clone()).collect();
    let busy: Vec<BusyInterval> = busy_intervals(&owned, lo - opts.buffer_before - Duration::seconds(1), hi + opts.buffer_after + Duration::seconds(1), &BusyOptions::default())
        .into_iter()
        .filter(|b| blocks_time(b.status, opts.tentative_blocks))
        .collect();
    for o in occs {
        let (s, e) = (o.start - opts.buffer_before, o.end + opts.buffer_after);
        let with: Vec<ConflictWith> = busy
            .iter()
            .filter(|b| b.start < e && b.end > s || (b.end <= b.start && b.start >= s && b.start < e))
            .map(|b| {
                let c = &owned[b.item];
                ConflictWith { uid: c.uid.clone(), subject: c.subject.clone(), organizer: c.organizer.as_ref().map(|p| p.email.clone()), start: b.start, end: b.end, status: b.status }
            })
            .collect();
        if !with.is_empty() {
            report.conflicts.push(Conflict { occurrence: o, with });
        }
    }
    report
}

/// Booking policy of a resource mailbox (Exchange `Set-CalendarProcessing` settings that decide on conflicts).
#[derive(Debug, Clone)]
pub struct BookingPolicy {
    /// `AllowConflicts`: accept requests that conflict.
    pub allow_conflicts: bool,
    /// `AllowRecurringMeetings`.
    pub allow_recurring_meetings: bool,
    /// `MaximumConflictInstances`: conflicting occurrences a new recurring meeting may have (with
    /// `AllowConflicts` off).
    pub maximum_conflict_instances: u32,
    /// `ConflictPercentageAllowed`: percentage of a recurring series that may conflict (0..=100).
    pub conflict_percentage_allowed: u32,
    /// `MaximumDurationInMinutes` (0: unlimited).
    pub maximum_duration_minutes: u32,
    /// `BookingWindowInDays` with `EnforceSchedulingHorizon` (0: unlimited).
    pub booking_window_days: u32,
}

impl Default for BookingPolicy {
    /// Exchange defaults for a room mailbox: no conflicts, recurring allowed, 24 h, 180 days.
    fn default() -> Self {
        BookingPolicy { allow_conflicts: false, allow_recurring_meetings: true, maximum_conflict_instances: 0, conflict_percentage_allowed: 0, maximum_duration_minutes: 1440, booking_window_days: 180 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeclineReason {
    RecurringNotAllowed,
    /// Single meeting conflicts (or a series conflicts more than allowed).
    Conflict { count: usize, percent: f64 },
    TooLong { minutes: i64, maximum: u32 },
    OutsideBookingWindow,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Accept,
    Decline(DeclineReason),
}

impl BookingPolicy {
    /// Decides on a request: `report` comes from [`check_conflicts`] for the same `proposed` item.
    ///
    /// * recurring series when they are not allowed: decline,
    /// * longer than the maximum duration: decline,
    /// * starting after `now + booking window` (or, for series, ending after it unless infinite): decline,
    /// * conflicts: accepted with `allow_conflicts`; a single meeting otherwise declines on any conflict;
    ///   a series declines when more than `maximum_conflict_instances` occurrences conflict or more than
    ///   `conflict_percentage_allowed` percent of them do.
    pub fn evaluate(&self, proposed: &CalendarItem, report: &ConflictReport, now: DateTime<Utc>) -> Decision {
        let recurring = proposed.recurrence.is_some();
        if recurring && !self.allow_recurring_meetings {
            return Decision::Decline(DeclineReason::RecurringNotAllowed);
        }
        if let (Some(s), Some(e)) = (proposed.start, proposed.end) {
            let minutes = (e - s).num_minutes();
            if self.maximum_duration_minutes > 0 && minutes > i64::from(self.maximum_duration_minutes) {
                return Decision::Decline(DeclineReason::TooLong { minutes, maximum: self.maximum_duration_minutes });
            }
            if self.booking_window_days > 0 {
                let limit = now + Duration::days(i64::from(self.booking_window_days));
                let last = if recurring { crate::series::Series::from_item(proposed).ok().and_then(|x| x.last_start()) } else { Some(s) };
                if last.is_some_and(|l| l > limit) || (recurring && s > limit) {
                    return Decision::Decline(DeclineReason::OutsideBookingWindow);
                }
            }
        }
        let count = report.conflict_count();
        if count == 0 || self.allow_conflicts {
            return Decision::Accept;
        }
        let percent = report.percent();
        let allowed = recurring && count <= self.maximum_conflict_instances as usize && percent <= f64::from(self.conflict_percentage_allowed);
        if allowed { Decision::Accept } else { Decision::Decline(DeclineReason::Conflict { count, percent }) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use ex_pim::{CalendarException, Recurrence, RecurrencePattern, RecurrenceRange, Weekday};

    fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
    }
    fn single(uid: &str, s: DateTime<Utc>, mins: i64, busy: BusyStatus) -> CalendarItem {
        CalendarItem { uid: uid.into(), subject: uid.into(), start: Some(s), end: Some(s + Duration::minutes(mins)), busy, ..Default::default() }
    }
    fn weekly(uid: &str, s: DateTime<Utc>, mins: i64, days: Vec<Weekday>, range: RecurrenceRange, zone: &str) -> CalendarItem {
        CalendarItem {
            recurrence: Some(Recurrence { pattern: RecurrencePattern::Weekly { days }, interval: 1, range, first_day_of_week: None }),
            timezone: Some(zone.into()),
            ..single(uid, s, mins, BusyStatus::Busy)
        }
    }

    #[test]
    fn merged_digits_match_the_lab() {
        // tests/live/cal_freebusy.py: Free 0, Tentative 1, Busy 2, OOF 3, WorkingElsewhere 0; 30 minute slots.
        let day = utc(2027, 1, 9, 8, 0);
        let blocks: Vec<Block> = [BusyStatus::Free, BusyStatus::Tentative, BusyStatus::Busy, BusyStatus::OutOfOffice, BusyStatus::WorkingElsewhere]
            .iter()
            .enumerate()
            .map(|(i, s)| Block { start: day + Duration::hours(2 * i as i64), end: day + Duration::hours(2 * i as i64 + 1), status: *s })
            .collect();
        assert_eq!(merged_free_busy(&blocks, day, day + Duration::hours(10), 30), "00001100220033000000");
        // A partial last slot counts as a slot.
        assert_eq!(merged_free_busy(&blocks, day, day + Duration::minutes(70), 30), "000");
        assert!(valid_merged_interval(5) && valid_merged_interval(1440) && !valid_merged_interval(4) && !valid_merged_interval(1441));
    }

    #[test]
    fn busy_intervals_skip_free_declined_cancelled() {
        let mut declined = single("d", utc(2026, 12, 7, 9, 0), 60, BusyStatus::Busy);
        declined.my_response = Some(ResponseStatus::Declined);
        let mut cancelled = single("c", utc(2026, 12, 7, 11, 0), 60, BusyStatus::Busy);
        cancelled.is_cancelled = true;
        let items = vec![single("a", utc(2026, 12, 7, 8, 0), 60, BusyStatus::Busy), single("f", utc(2026, 12, 7, 10, 0), 60, BusyStatus::Free), declined, cancelled, single("t", utc(2026, 12, 7, 12, 0), 60, BusyStatus::Tentative)];
        let b = busy_intervals(&items, utc(2026, 12, 7, 0, 0), utc(2026, 12, 8, 0, 0), &BusyOptions::default());
        assert_eq!(b.iter().map(|x| x.uid.as_str()).collect::<Vec<_>>(), vec!["a", "t"]);
        let all = busy_intervals(&items, utc(2026, 12, 7, 0, 0), utc(2026, 12, 8, 0, 0), &BusyOptions { include_free: true, ..Default::default() });
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn recurring_busy_uses_zone_and_exceptions() {
        let mut s = weekly("s", utc(2026, 3, 23, 8, 0), 60, vec![Weekday::Monday], RecurrenceRange::NoEnd, "Europe/Berlin");
        s.exceptions = vec![CalendarException { original_start: Some(utc(2026, 4, 6, 7, 0)), start: Some(utc(2026, 4, 6, 12, 0)), end: Some(utc(2026, 4, 6, 13, 0)), busy: BusyStatus::Free, ..Default::default() }];
        let b = busy_intervals(&[s], utc(2026, 3, 29, 0, 0), utc(2026, 4, 14, 0, 0), &BusyOptions::default());
        // Mar 30 07:00Z (CEST), Apr 6 is a Free exception (skipped), Apr 13 07:00Z.
        assert_eq!(b.iter().map(|x| x.start).collect::<Vec<_>>(), vec![utc(2026, 3, 30, 7, 0), utc(2026, 4, 13, 7, 0)]);
    }

    #[test]
    fn merge_and_free_busy_string() {
        let items = vec![
            single("a", utc(2026, 12, 7, 9, 0), 60, BusyStatus::Busy),
            single("b", utc(2026, 12, 7, 9, 30), 60, BusyStatus::Tentative),
            single("c", utc(2026, 12, 7, 11, 0), 30, BusyStatus::OutOfOffice),
            single("d", utc(2026, 12, 7, 11, 30), 30, BusyStatus::OutOfOffice),
        ];
        let iv = busy_intervals(&items, utc(2026, 12, 7, 0, 0), utc(2026, 12, 8, 0, 0), &BusyOptions::default());
        let m = merge(&iv);
        assert_eq!(m, vec![
            Block { start: utc(2026, 12, 7, 9, 0), end: utc(2026, 12, 7, 10, 0), status: BusyStatus::Busy },
            Block { start: utc(2026, 12, 7, 10, 0), end: utc(2026, 12, 7, 10, 30), status: BusyStatus::Tentative },
            Block { start: utc(2026, 12, 7, 11, 0), end: utc(2026, 12, 7, 12, 0), status: BusyStatus::OutOfOffice },
        ]);
        let s = merged_free_busy(&m, utc(2026, 12, 7, 8, 30), utc(2026, 12, 7, 12, 30), 30);
        assert_eq!(s, "02210330");
        assert!(is_free(&m, utc(2026, 12, 7, 10, 30), utc(2026, 12, 7, 11, 0), true));
        assert!(!is_free(&m, utc(2026, 12, 7, 10, 0), utc(2026, 12, 7, 10, 30), true));
        assert!(is_free(&m, utc(2026, 12, 7, 10, 0), utc(2026, 12, 7, 10, 30), false));
    }

    #[test]
    fn single_meeting_conflict() {
        let room = vec![single("existing", utc(2026, 12, 7, 9, 0), 60, BusyStatus::Busy)];
        let r = check_conflicts(&single("new", utc(2026, 12, 7, 9, 30), 60, BusyStatus::Busy), &room, &ConflictOptions::default());
        assert_eq!((r.checked, r.conflict_count()), (1, 1));
        assert_eq!(r.conflicts[0].with[0].uid, "existing");
        let r = check_conflicts(&single("new", utc(2026, 12, 7, 10, 0), 60, BusyStatus::Busy), &room, &ConflictOptions::default());
        assert_eq!(r.conflict_count(), 0);
        // Setup buffer makes the adjacent meeting conflict.
        let o = ConflictOptions { buffer_before: Duration::minutes(15), ..Default::default() };
        assert_eq!(check_conflicts(&single("new", utc(2026, 12, 7, 10, 0), 60, BusyStatus::Busy), &room, &o).conflict_count(), 1);
        // Updating an existing booking does not conflict with itself.
        assert_eq!(check_conflicts(&single("existing", utc(2026, 12, 7, 9, 15), 60, BusyStatus::Busy), &room, &ConflictOptions::default()).conflict_count(), 0);
        // Tentative bookings block unless configured otherwise.
        let room = vec![single("tent", utc(2026, 12, 7, 9, 0), 60, BusyStatus::Tentative)];
        assert_eq!(check_conflicts(&single("new", utc(2026, 12, 7, 9, 0), 60, BusyStatus::Busy), &room, &ConflictOptions::default()).conflict_count(), 1);
        let o = ConflictOptions { tentative_blocks: false, ..Default::default() };
        assert_eq!(check_conflicts(&single("new", utc(2026, 12, 7, 9, 0), 60, BusyStatus::Busy), &room, &o).conflict_count(), 0);
    }

    #[test]
    fn recurring_meeting_conflict_counting_and_policy() {
        // Proposed: Mondays 09:00-10:00 Berlin for 10 weeks from 2026-03-02 (crosses DST on Mar 29).
        let proposed = weekly("series", utc(2026, 3, 2, 8, 0), 60, vec![Weekday::Monday], RecurrenceRange::Count { occurrences: 10 }, "Europe/Berlin");
        // Existing one-offs on the 2nd, 4th and 5th Monday (Mar 9, Mar 30, Apr 6), at the right local time.
        let room = vec![
            single("x1", utc(2026, 3, 9, 8, 30), 60, BusyStatus::Busy),
            single("x2", utc(2026, 3, 30, 7, 0), 60, BusyStatus::Busy),
            single("x3", utc(2026, 4, 6, 6, 59), 30, BusyStatus::Busy),
            // A booking at 08:00Z on Mar 30 would collide with a UTC-based series but not with a Berlin one.
            single("no", utc(2026, 3, 30, 8, 0), 60, BusyStatus::Busy),
        ];
        let r = check_conflicts(&proposed, &room, &ConflictOptions::default());
        assert_eq!(r.checked, 10);
        assert_eq!(r.conflict_count(), 3, "{:?}", r.conflicts.iter().map(|c| c.occurrence.start).collect::<Vec<_>>());
        assert!(r.conflicts.iter().all(|c| c.with.iter().all(|w| w.uid != "no")));
        assert!((r.percent() - 30.0).abs() < 1e-9);
        assert_eq!(r.conflicts[1].occurrence.start, utc(2026, 3, 30, 7, 0));

        let now = utc(2026, 2, 1, 0, 0);
        let mut p = BookingPolicy::default();
        assert!(matches!(p.evaluate(&proposed, &r, now), Decision::Decline(DeclineReason::Conflict { count: 3, .. })));
        p.maximum_conflict_instances = 3;
        assert!(matches!(p.evaluate(&proposed, &r, now), Decision::Decline(_)), "percentage still 0");
        p.conflict_percentage_allowed = 30;
        assert_eq!(p.evaluate(&proposed, &r, now), Decision::Accept);
        p.maximum_conflict_instances = 2;
        assert!(matches!(p.evaluate(&proposed, &r, now), Decision::Decline(_)));
        p = BookingPolicy { allow_conflicts: true, ..Default::default() };
        assert_eq!(p.evaluate(&proposed, &r, now), Decision::Accept);
        // A single meeting never gets the series allowance.
        let single_report = check_conflicts(&single("n", utc(2026, 3, 9, 8, 30), 30, BusyStatus::Busy), &room, &ConflictOptions::default());
        let q = BookingPolicy { maximum_conflict_instances: 5, conflict_percentage_allowed: 100, ..Default::default() };
        assert!(matches!(q.evaluate(&single("n", utc(2026, 3, 9, 8, 30), 30, BusyStatus::Busy), &single_report, now), Decision::Decline(_)));
    }

    #[test]
    fn infinite_series_is_bounded_by_horizon() {
        let proposed = weekly("inf", utc(2026, 3, 2, 8, 0), 60, vec![Weekday::Monday], RecurrenceRange::NoEnd, "Europe/Berlin");
        let r = check_conflicts(&proposed, &[], &ConflictOptions { horizon: Some(utc(2026, 4, 1, 0, 0)), ..Default::default() });
        assert_eq!(r.checked, 5);
        let r = check_conflicts(&proposed, &[], &ConflictOptions::default());
        assert!((52..=54).contains(&r.checked));
        let r = check_conflicts(&proposed, &[], &ConflictOptions { max_occurrences: 7, ..Default::default() });
        assert_eq!((r.checked, r.truncated), (7, true));
    }

    #[test]
    fn policy_limits() {
        let p = BookingPolicy { maximum_duration_minutes: 120, ..Default::default() };
        let now = utc(2026, 12, 1, 0, 0);
        let long = single("l", utc(2026, 12, 7, 9, 0), 180, BusyStatus::Busy);
        assert!(matches!(p.evaluate(&long, &ConflictReport::default(), now), Decision::Decline(DeclineReason::TooLong { minutes: 180, maximum: 120 })));
        let far = single("f", utc(2027, 12, 7, 9, 0), 60, BusyStatus::Busy);
        assert_eq!(p.evaluate(&far, &ConflictReport::default(), now), Decision::Decline(DeclineReason::OutsideBookingWindow));
        let series = weekly("s", utc(2026, 12, 7, 9, 0), 60, vec![Weekday::Monday], RecurrenceRange::Count { occurrences: 100 }, "UTC");
        assert_eq!(p.evaluate(&series, &ConflictReport::default(), now), Decision::Decline(DeclineReason::OutsideBookingWindow));
        let q = BookingPolicy { allow_recurring_meetings: false, ..Default::default() };
        assert_eq!(q.evaluate(&series, &ConflictReport::default(), now), Decision::Decline(DeclineReason::RecurringNotAllowed));
        let ok = single("ok", utc(2026, 12, 7, 9, 0), 60, BusyStatus::Busy);
        assert_eq!(p.evaluate(&ok, &ConflictReport::default(), now), Decision::Accept);
    }
}
