//! Recurring series: expansion of a recurrence in the series time zone, with exceptions and deleted occurrences.
//!
//! Occurrences are generated in local time (the wall-clock time of the first occurrence in the series zone), so a
//! meeting at 09:00 Berlin time stays at 09:00 across the DST changes and moves by an hour in UTC. This is what
//! Exchange and every calendar client do; a recurrence stored as UTC instants would drift.

use crate::error::{Error, Result};
use crate::recur::{RRule, Until, rule_from_pim};
use crate::tz::Zone;
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use ex_pim::{BusyStatus, CalendarItem};

/// One concrete occurrence of an appointment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// Start of the occurrence as the pattern generates it (`RECURRENCE-ID`, EWS `OriginalStart`); equals
    /// `start` unless the occurrence was moved by an exception.
    pub original_start: DateTime<Utc>,
    pub all_day: bool,
    /// Index into [`CalendarItem::exceptions`] when this is a modified occurrence.
    pub exception: Option<usize>,
}

impl Occurrence {
    /// True when the occurrence overlaps `[from, to)` (zero-length ones when they start inside).
    pub fn overlaps(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> bool {
        if self.end <= self.start { self.start >= from && self.start < to } else { self.start < to && self.end > from }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Span {
    Elapsed(Duration),
    Days(i64),
}

#[derive(Debug, Clone)]
struct Replaced {
    original: DateTime<Utc>,
    original_date: NaiveDate,
    /// For exceptions: index and times.
    exception: Option<(usize, DateTime<Utc>, DateTime<Utc>, bool)>,
}

/// A recurring appointment ready for expansion.
#[derive(Debug, Clone)]
pub struct Series {
    zone: Zone,
    all_day: bool,
    start_local: NaiveDateTime,
    span: Span,
    rule: RRule,
    deleted: Vec<Replaced>,
    exceptions: Vec<Replaced>,
}

/// Safety limits against hostile or absurd rules.
const MAX_ITERATIONS: usize = 200_000;

impl Series {
    /// Builds the series of a recurring item. Errors when the item has no recurrence or no start.
    pub fn from_item(c: &CalendarItem) -> Result<Series> {
        let rec = c.recurrence.as_ref().ok_or_else(|| Error::invalid("item is not recurring"))?;
        let start = c.start.ok_or_else(|| Error::invalid("recurring item without a start"))?;
        let end = c.end.unwrap_or(start);
        let zone = Zone::for_item(c);
        let (start_local, span) = if c.all_day {
            let (sd, ed) = (all_day_date(&zone, start), all_day_date(&zone, end));
            (sd.and_hms_opt(0, 0, 0).unwrap(), Span::Days((ed - sd).num_days().max(1)))
        } else {
            (zone.to_local(start), Span::Elapsed((end - start).max(Duration::zero())))
        };
        let mut s = Series { zone, all_day: c.all_day, start_local, span, rule: rule_from_pim(rec), deleted: vec![], exceptions: vec![] };
        for d in &c.deleted_occurrences {
            let r = s.replaced(*d, None);
            s.deleted.push(r);
        }
        for (i, e) in c.exceptions.iter().enumerate() {
            let Some(orig) = e.original_start else { continue };
            let dur = s.occurrence_length(orig);
            let (es, ee) = match (e.start, e.end) {
                (Some(a), Some(b)) => (a, b.max(a)),
                (Some(a), None) => (a, a + dur),
                (None, _) => (orig, orig + dur),
            };
            let r = s.replaced(orig, Some((i, es, ee, e.all_day)));
            s.exceptions.push(r);
        }
        Ok(s)
    }

    /// A series from parts (for callers that do not have a `CalendarItem`, e.g. iCalendar import).
    pub fn new(zone: Zone, start_local: NaiveDateTime, duration: Duration, all_day: bool, rule: RRule) -> Series {
        let span = if all_day { Span::Days((duration.num_days()).max(1)) } else { Span::Elapsed(duration) };
        Series { zone, all_day, start_local, span, rule, deleted: vec![], exceptions: vec![] }
    }

    /// Adds deleted occurrences (their original start).
    pub fn with_deleted(mut self, d: impl IntoIterator<Item = DateTime<Utc>>) -> Series {
        for t in d {
            let r = self.replaced(t, None);
            self.deleted.push(r);
        }
        self
    }

    pub fn zone(&self) -> &Zone {
        &self.zone
    }
    pub fn rule(&self) -> &RRule {
        &self.rule
    }
    pub fn start_local(&self) -> NaiveDateTime {
        self.start_local
    }
    pub fn is_all_day(&self) -> bool {
        self.all_day
    }

    fn replaced(&self, original: DateTime<Utc>, exception: Option<(usize, DateTime<Utc>, DateTime<Utc>, bool)>) -> Replaced {
        let original_date = if self.all_day { all_day_date(&self.zone, original) } else { self.zone.to_local(original).date() };
        Replaced { original, original_date, exception }
    }

    fn occurrence_instants(&self, local: NaiveDateTime) -> (DateTime<Utc>, DateTime<Utc>) {
        let start = self.zone.local_to_utc(local);
        let end = match self.span {
            Span::Elapsed(d) => start + d,
            Span::Days(n) => self.zone.local_to_utc(local + Duration::days(n)),
        };
        (start, end)
    }

    fn occurrence_length(&self, at: DateTime<Utc>) -> Duration {
        match self.span {
            Span::Elapsed(d) => d,
            Span::Days(n) => {
                let l = self.zone.to_local(at);
                self.zone.local_to_utc(l + Duration::days(n)) - at
            }
        }
    }

    fn find(list: &[Replaced], inst: DateTime<Utc>, date: NaiveDate) -> Option<&Replaced> {
        list.iter().find(|r| r.original == inst).or_else(|| list.iter().find(|r| r.original_date == date))
    }

    fn until_instant(&self) -> Option<DateTime<Utc>> {
        match self.rule.until {
            Some(Until::Utc(t)) => Some(t),
            _ => None,
        }
    }

    /// Occurrences overlapping `[from, to)`, in start order, with exceptions applied and deleted ones removed.
    /// Only the part of an infinite series inside the window is generated.
    pub fn occurrences(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<Occurrence> {
        self.occurrences_limited(from, to, usize::MAX)
    }

    /// Like [`Series::occurrences`] but stops after `max` results (by start time).
    pub fn occurrences_limited(&self, from: DateTime<Utc>, to: DateTime<Utc>, max: usize) -> Vec<Occurrence> {
        let mut out: Vec<Occurrence> = vec![];
        if to <= from {
            return out;
        }
        let margin = match self.span {
            Span::Elapsed(d) => d,
            Span::Days(n) => Duration::days(n + 1),
        } + Duration::days(2);
        let skip = self.zone.to_local(from - margin).date();
        let until = self.until_instant();
        for (n, local) in self.rule.iter_local(self.start_local, Some(skip)).enumerate() {
            if n >= MAX_ITERATIONS {
                break;
            }
            let (s, e) = self.occurrence_instants(local);
            if until.is_some_and(|u| s > u) || s >= to {
                break;
            }
            if e <= from && !(e == s && s >= from) {
                continue;
            }
            if Self::find(&self.deleted, s, local.date()).is_some() || Self::find(&self.exceptions, s, local.date()).is_some() {
                continue;
            }
            out.push(Occurrence { start: s, end: e, original_start: s, all_day: self.all_day, exception: None });
        }
        for r in &self.exceptions {
            if let Some((i, s, e, all_day)) = r.exception {
                let o = Occurrence { start: s, end: e, original_start: r.original, all_day, exception: Some(i) };
                if o.overlaps(from, to) {
                    out.push(o);
                }
            }
        }
        out.sort_by_key(|o| (o.start, o.original_start));
        out.truncate(max);
        out
    }

    /// The occurrence with the given original start (an exception when one exists), `None` when the pattern has no
    /// such occurrence or it was deleted.
    pub fn occurrence_at(&self, original: DateTime<Utc>) -> Option<Occurrence> {
        let day = Duration::days(1);
        let date = if self.all_day { all_day_date(&self.zone, original) } else { self.zone.to_local(original).date() };
        let found = self
            .rule
            .iter_local(self.start_local, Some(date - Duration::days(1)))
            .take_while(|l| l.date() <= date + day)
            .take(MAX_ITERATIONS)
            .map(|l| (l, self.occurrence_instants(l)))
            .find(|(l, (s, _))| *s == original || l.date() == date)?;
        let (local, (s, e)) = found;
        if Self::find(&self.deleted, s, local.date()).is_some() {
            return None;
        }
        if let Some(Replaced { original, exception: Some((i, es, ee, ad)), .. }) = Self::find(&self.exceptions, s, local.date()) {
            return Some(Occurrence { start: *es, end: *ee, original_start: *original, all_day: *ad, exception: Some(*i) });
        }
        if self.until_instant().is_some_and(|u| s > u) {
            return None;
        }
        Some(Occurrence { start: s, end: e, original_start: s, all_day: self.all_day, exception: None })
    }

    /// Whether the pattern generates an occurrence starting at `original` (deleted or modified ones included).
    pub fn generates(&self, original: DateTime<Utc>) -> bool {
        let date = if self.all_day { all_day_date(&self.zone, original) } else { self.zone.to_local(original).date() };
        self.rule
            .iter_local(self.start_local, Some(date - Duration::days(1)))
            .take_while(|l| l.date() <= date + Duration::days(1))
            .take(MAX_ITERATIONS)
            .any(|l| self.occurrence_instants(l).0 == original)
    }

    /// True for `COUNT` / `UNTIL` series.
    pub fn is_finite(&self) -> bool {
        self.rule.count.is_some() || self.rule.until.is_some()
    }

    /// Number of occurrences the pattern generates (deleted ones included, as `COUNT` counts them) for a finite
    /// series; `None` for an infinite one.
    pub fn pattern_count(&self) -> Option<usize> {
        if !self.is_finite() {
            return None;
        }
        let until = self.until_instant();
        Some(self.rule.iter_local(self.start_local, None).take(MAX_ITERATIONS).take_while(|l| until.is_none_or(|u| self.occurrence_instants(*l).0 <= u)).count())
    }

    /// Start of the last occurrence of a finite series (modifications ignored).
    pub fn last_start(&self) -> Option<DateTime<Utc>> {
        if !self.is_finite() {
            return None;
        }
        let until = self.until_instant();
        self.rule.iter_local(self.start_local, None).take(MAX_ITERATIONS).map(|l| self.occurrence_instants(l).0).take_while(|s| until.is_none_or(|u| *s <= u)).last()
    }
}

/// Local calendar date of an all-day instant: midnight in the zone, or (clients that store all-day events as
/// midnight UTC) the UTC date.
pub(crate) fn all_day_date(zone: &Zone, t: DateTime<Utc>) -> NaiveDate {
    let l = zone.to_local(t);
    if l.time() == chrono::NaiveTime::MIN { l.date() } else { t.date_naive() }
}

/// Occurrences of any calendar item inside `[from, to)`: the item itself for a single appointment, the expanded
/// series for a recurring one.
pub fn expand(c: &CalendarItem, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<Occurrence> {
    expand_limited(c, from, to, usize::MAX)
}

pub fn expand_limited(c: &CalendarItem, from: DateTime<Utc>, to: DateTime<Utc>, max: usize) -> Vec<Occurrence> {
    let Some(start) = c.start else { return vec![] };
    if c.recurrence.is_some() {
        return match Series::from_item(c) {
            Ok(s) => s.occurrences_limited(from, to, max),
            Err(_) => vec![],
        };
    }
    let end = c.end.unwrap_or(start);
    let o = Occurrence { start, end, original_start: start, all_day: c.all_day, exception: None };
    if o.overlaps(from, to) { vec![o] } else { vec![] }
}

/// Busy status of an occurrence: the exception's own status for modified occurrences.
pub fn occurrence_busy(c: &CalendarItem, o: &Occurrence) -> BusyStatus {
    o.exception.and_then(|i| c.exceptions.get(i)).map_or(c.busy, |e| e.busy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use ex_pim::{CalendarException, Recurrence, RecurrencePattern, RecurrenceRange, Weekday};

    fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
    }

    fn weekly(zone: &str, start: DateTime<Utc>, days: Vec<Weekday>, range: RecurrenceRange) -> CalendarItem {
        CalendarItem {
            subject: "Series".into(),
            start: Some(start),
            end: Some(start + Duration::hours(1)),
            timezone: Some(zone.into()),
            recurrence: Some(Recurrence { pattern: RecurrencePattern::Weekly { days }, interval: 1, range, first_day_of_week: None }),
            ..Default::default()
        }
    }

    fn starts(c: &CalendarItem, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<DateTime<Utc>> {
        expand(c, from, to).into_iter().map(|o| o.start).collect()
    }

    #[test]
    fn weekly_berlin_keeps_wall_clock_across_eu_dst() {
        // Mondays 09:00 Berlin starting 2026-03-23 (CET, 08:00Z); DST starts Sunday 2026-03-29.
        let c = weekly("Europe/Berlin", utc(2026, 3, 23, 8, 0), vec![Weekday::Monday], RecurrenceRange::NoEnd);
        let s = starts(&c, utc(2026, 3, 1, 0, 0), utc(2026, 4, 10, 0, 0));
        assert_eq!(s, vec![utc(2026, 3, 23, 8, 0), utc(2026, 3, 30, 7, 0), utc(2026, 4, 6, 7, 0)]);
        // And back in October.
        let s = starts(&c, utc(2026, 10, 20, 0, 0), utc(2026, 11, 5, 0, 0));
        assert_eq!(s, vec![utc(2026, 10, 26, 8, 0), utc(2026, 11, 2, 8, 0)]);
    }

    #[test]
    fn windows_zone_name_and_us_dst() {
        // Tuesdays 10:00 Pacific; DST starts 2026-03-08, ends 2026-11-01.
        let c = weekly("Pacific Standard Time", utc(2026, 3, 3, 18, 0), vec![Weekday::Tuesday], RecurrenceRange::Count { occurrences: 100 });
        let s = starts(&c, utc(2026, 3, 1, 0, 0), utc(2026, 3, 20, 0, 0));
        assert_eq!(s, vec![utc(2026, 3, 3, 18, 0), utc(2026, 3, 10, 17, 0), utc(2026, 3, 17, 17, 0)]);
        let s = starts(&c, utc(2026, 10, 25, 0, 0), utc(2026, 11, 12, 0, 0));
        assert_eq!(s, vec![utc(2026, 10, 27, 17, 0), utc(2026, 11, 3, 18, 0), utc(2026, 11, 10, 18, 0)]);
    }

    #[test]
    fn southern_hemisphere_sydney() {
        // Fridays 15:00 Sydney starting 2026-03-27 (AEDT +11 = 04:00Z); DST ends Sun 2026-04-05, starts 2026-10-04.
        let c = weekly("AUS Eastern Standard Time", utc(2026, 3, 27, 4, 0), vec![Weekday::Friday], RecurrenceRange::NoEnd);
        let s = starts(&c, utc(2026, 3, 25, 0, 0), utc(2026, 4, 12, 0, 0));
        assert_eq!(s, vec![utc(2026, 3, 27, 4, 0), utc(2026, 4, 3, 4, 0), utc(2026, 4, 10, 5, 0)]);
        let s = starts(&c, utc(2026, 10, 1, 0, 0), utc(2026, 10, 12, 0, 0));
        assert_eq!(s, vec![utc(2026, 10, 2, 5, 0), utc(2026, 10, 9, 4, 0)]);
    }

    #[test]
    fn utc_series_does_not_follow_dst() {
        let mut c = weekly("UTC", utc(2026, 3, 23, 8, 0), vec![Weekday::Monday], RecurrenceRange::NoEnd);
        assert_eq!(starts(&c, utc(2026, 3, 29, 0, 0), utc(2026, 4, 2, 0, 0)), vec![utc(2026, 3, 30, 8, 0)]);
        // No zone at all behaves like UTC.
        c.timezone = None;
        assert_eq!(starts(&c, utc(2026, 3, 29, 0, 0), utc(2026, 4, 2, 0, 0)), vec![utc(2026, 3, 30, 8, 0)]);
    }

    #[test]
    fn rule_zone_from_client_blob_is_used_when_name_is_unknown() {
        let mut c = weekly("Contoso HQ", utc(2026, 3, 23, 8, 0), vec![Weekday::Monday], RecurrenceRange::NoEnd);
        c.time_zone_rules = Some(Zone::iana("Europe/Berlin").unwrap().to_rules(2026));
        assert_eq!(starts(&c, utc(2026, 3, 29, 0, 0), utc(2026, 4, 2, 0, 0)), vec![utc(2026, 3, 30, 7, 0)]);
        // A definition that matches no IANA zone is evaluated by its rules.
        let mut custom = Zone::iana("Europe/Berlin").unwrap().to_rules(2026);
        custom.name = "Custom".into();
        custom.rules[0].bias = -77;
        c.timezone = None;
        c.time_zone_rules = Some(custom);
        let z = Zone::for_item(&c);
        assert_eq!(z.iana_name(), None);
        assert_eq!(z.offset_at(utc(2026, 1, 15, 0, 0)), 77 * 60);
    }

    #[test]
    fn monthly_last_weekday_and_fourth_weekday_across_dst() {
        // Last Friday of the month, 16:00 New York. 2026-10-30 is EDT, 2026-11-27 is EST.
        let mut c = CalendarItem {
            start: Some(utc(2026, 9, 25, 20, 0)),
            end: Some(utc(2026, 9, 25, 21, 0)),
            timezone: Some("Eastern Standard Time".into()),
            recurrence: Some(Recurrence { pattern: RecurrencePattern::MonthlyByWeekday { week: 5, days: vec![Weekday::Friday] }, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: None }),
            ..Default::default()
        };
        assert_eq!(starts(&c, utc(2026, 9, 1, 0, 0), utc(2027, 1, 1, 0, 0)), vec![utc(2026, 9, 25, 20, 0), utc(2026, 10, 30, 20, 0), utc(2026, 11, 27, 21, 0), utc(2026, 12, 25, 21, 0)]);
        // Fourth Thursday (Thanksgiving).
        c.recurrence = Some(Recurrence { pattern: RecurrencePattern::MonthlyByWeekday { week: 4, days: vec![Weekday::Thursday] }, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: None });
        c.start = Some(utc(2026, 10, 22, 20, 0));
        c.end = Some(utc(2026, 10, 22, 21, 0));
        assert_eq!(starts(&c, utc(2026, 10, 1, 0, 0), utc(2026, 12, 31, 0, 0)), vec![utc(2026, 10, 22, 20, 0), utc(2026, 11, 26, 21, 0), utc(2026, 12, 24, 21, 0)]);
    }

    #[test]
    fn yearly_feb_29_clamps_like_exchange() {
        let c = CalendarItem {
            start: Some(utc(2024, 2, 29, 9, 0)),
            end: Some(utc(2024, 2, 29, 10, 0)),
            recurrence: Some(Recurrence { pattern: RecurrencePattern::YearlyByDate { month: 2, day: 29 }, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: None }),
            ..Default::default()
        };
        assert_eq!(starts(&c, utc(2024, 1, 1, 0, 0), utc(2029, 1, 1, 0, 0)), vec![utc(2024, 2, 29, 9, 0), utc(2025, 2, 28, 9, 0), utc(2026, 2, 28, 9, 0), utc(2027, 2, 28, 9, 0), utc(2028, 2, 29, 9, 0)]);
    }

    #[test]
    fn exceptions_and_deleted_occurrences() {
        let mut c = weekly("Europe/Berlin", utc(2026, 11, 2, 8, 0), vec![Weekday::Monday], RecurrenceRange::Count { occurrences: 6 });
        c.deleted_occurrences = vec![utc(2026, 11, 16, 8, 0)];
        c.exceptions = vec![CalendarException {
            original_start: Some(utc(2026, 11, 9, 8, 0)),
            start: Some(utc(2026, 11, 10, 13, 0)),
            end: Some(utc(2026, 11, 10, 14, 30)),
            subject: "Moved".into(),
            location: "Room 2".into(),
            busy: BusyStatus::Tentative,
            ..Default::default()
        }];
        let all = expand(&c, utc(2026, 11, 1, 0, 0), utc(2027, 1, 1, 0, 0));
        let s: Vec<_> = all.iter().map(|o| o.start).collect();
        // 6 pattern occurrences: Nov 2, 9(moved), 16(deleted), 23, 30, Dec 7.
        assert_eq!(s, vec![utc(2026, 11, 2, 8, 0), utc(2026, 11, 10, 13, 0), utc(2026, 11, 23, 8, 0), utc(2026, 11, 30, 8, 0), utc(2026, 12, 7, 8, 0)]);
        assert_eq!(all[1].exception, Some(0));
        assert_eq!(all[1].original_start, utc(2026, 11, 9, 8, 0));
        assert_eq!(all[1].end, utc(2026, 11, 10, 14, 30));
        assert_eq!(occurrence_busy(&c, &all[1]), BusyStatus::Tentative);
        assert_eq!(occurrence_busy(&c, &all[0]), BusyStatus::Busy);
        // The window finds a moved occurrence by its new time, not its old one.
        assert!(expand(&c, utc(2026, 11, 9, 0, 0), utc(2026, 11, 10, 0, 0)).is_empty());
        assert_eq!(expand(&c, utc(2026, 11, 10, 0, 0), utc(2026, 11, 11, 0, 0)).len(), 1);
        let s = Series::from_item(&c).unwrap();
        assert!(s.occurrence_at(utc(2026, 11, 16, 8, 0)).is_none());
        assert_eq!(s.occurrence_at(utc(2026, 11, 9, 8, 0)).unwrap().start, utc(2026, 11, 10, 13, 0));
        assert_eq!(s.occurrence_at(utc(2026, 11, 23, 8, 0)).unwrap().exception, None);
        assert!(s.generates(utc(2026, 11, 16, 8, 0)));
        assert!(!s.generates(utc(2026, 11, 17, 8, 0)));
        assert_eq!(s.pattern_count(), Some(6));
        assert_eq!(s.last_start(), Some(utc(2026, 12, 7, 8, 0)));
    }

    #[test]
    fn exception_recorded_in_old_utc_offset_still_matches() {
        // An exception stored with the winter offset for a summer occurrence still hits the right day.
        let mut c = weekly("Europe/Berlin", utc(2026, 3, 23, 8, 0), vec![Weekday::Monday], RecurrenceRange::NoEnd);
        c.deleted_occurrences = vec![utc(2026, 4, 6, 8, 0)]; // real instant is 07:00Z
        let s = starts(&c, utc(2026, 4, 1, 0, 0), utc(2026, 4, 14, 0, 0));
        assert_eq!(s, vec![utc(2026, 4, 13, 7, 0)]);
    }

    #[test]
    fn all_day_series() {
        // Berlin all-day (midnight local), Monday weekly; stored as local midnight instants.
        let c = CalendarItem {
            start: Some(utc(2026, 3, 22, 23, 0)),
            end: Some(utc(2026, 3, 23, 23, 0)),
            all_day: true,
            timezone: Some("Europe/Berlin".into()),
            recurrence: Some(Recurrence { pattern: RecurrencePattern::Weekly { days: vec![Weekday::Monday] }, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: None }),
            ..Default::default()
        };
        let o = expand(&c, utc(2026, 3, 28, 0, 0), utc(2026, 4, 5, 0, 0));
        assert_eq!(o.len(), 1);
        assert_eq!((o[0].start, o[0].end), (utc(2026, 3, 29, 22, 0), utc(2026, 3, 30, 22, 0)));
        assert!(o[0].all_day);
        // iOS style: midnight UTC, no zone.
        let c = CalendarItem { start: Some(utc(2026, 12, 24, 0, 0)), end: Some(utc(2026, 12, 25, 0, 0)), all_day: true, recurrence: Some(Recurrence { pattern: RecurrencePattern::YearlyByDate { month: 12, day: 24 }, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: None }), ..Default::default() };
        let o = expand(&c, utc(2027, 12, 1, 0, 0), utc(2028, 1, 1, 0, 0));
        assert_eq!((o[0].start, o[0].end), (utc(2027, 12, 24, 0, 0), utc(2027, 12, 25, 0, 0)));
        // Multi-day all-day series keeps its length.
        let c = CalendarItem { start: Some(utc(2026, 12, 7, 0, 0)), end: Some(utc(2026, 12, 10, 0, 0)), all_day: true, recurrence: Some(Recurrence { pattern: RecurrencePattern::Daily, interval: 14, range: RecurrenceRange::NoEnd, first_day_of_week: None }), ..Default::default() };
        let o = expand(&c, utc(2026, 12, 21, 0, 0), utc(2026, 12, 22, 0, 0));
        assert_eq!(o[0].end - o[0].start, Duration::days(3));
    }

    #[test]
    fn infinite_series_far_from_start_is_cheap() {
        let c = CalendarItem {
            start: Some(utc(2000, 1, 3, 9, 0)),
            end: Some(utc(2000, 1, 3, 10, 0)),
            timezone: Some("Europe/Berlin".into()),
            recurrence: Some(Recurrence { pattern: RecurrencePattern::Daily, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: None }),
            ..Default::default()
        };
        let t = std::time::Instant::now();
        let o = expand(&c, utc(2090, 6, 1, 0, 0), utc(2090, 6, 8, 0, 0));
        assert_eq!(o.len(), 7);
        assert!(t.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(expand_limited(&c, utc(2026, 1, 1, 0, 0), utc(2100, 1, 1, 0, 0), 5).len(), 5);
        assert_eq!(Series::from_item(&c).unwrap().pattern_count(), None);
    }

    #[test]
    fn until_forms_end_the_series() {
        // Date-only until includes that whole day.
        let mut c = weekly("Europe/Berlin", utc(2026, 11, 2, 8, 0), vec![Weekday::Monday], RecurrenceRange::Until { date: utc(2026, 11, 16, 0, 0) });
        assert_eq!(starts(&c, utc(2026, 11, 1, 0, 0), utc(2027, 1, 1, 0, 0)).len(), 3);
        // Instant until is compared with the start instant.
        c.recurrence.as_mut().unwrap().range = RecurrenceRange::Until { date: utc(2026, 11, 16, 7, 59) };
        assert_eq!(starts(&c, utc(2026, 11, 1, 0, 0), utc(2027, 1, 1, 0, 0)).len(), 2);
        c.recurrence.as_mut().unwrap().range = RecurrenceRange::Until { date: utc(2026, 11, 16, 8, 0) };
        assert_eq!(starts(&c, utc(2026, 11, 1, 0, 0), utc(2027, 1, 1, 0, 0)).len(), 3);
    }

    #[test]
    fn overlapping_window_and_single_items() {
        let c = CalendarItem { start: Some(utc(2026, 12, 4, 9, 0)), end: Some(utc(2026, 12, 4, 10, 0)), ..Default::default() };
        assert_eq!(expand(&c, utc(2026, 12, 4, 9, 30), utc(2026, 12, 4, 9, 40)).len(), 1);
        assert!(expand(&c, utc(2026, 12, 4, 10, 0), utc(2026, 12, 4, 11, 0)).is_empty());
        assert!(expand(&CalendarItem::default(), utc(2026, 1, 1, 0, 0), utc(2027, 1, 1, 0, 0)).is_empty());
        // Long occurrence that began before the window.
        let c = weekly("UTC", utc(2026, 12, 1, 22, 0), vec![Weekday::Tuesday], RecurrenceRange::NoEnd);
        let mut c = c;
        c.end = Some(utc(2026, 12, 2, 6, 0));
        assert_eq!(expand(&c, utc(2026, 12, 2, 0, 0), utc(2026, 12, 2, 1, 0)).len(), 1);
    }

    #[test]
    fn non_recurring_item_is_not_a_series() {
        assert!(Series::from_item(&CalendarItem::default()).is_err());
        let c = CalendarItem { recurrence: Some(Recurrence { pattern: RecurrencePattern::Daily, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: None }), ..Default::default() };
        assert!(Series::from_item(&c).is_err());
    }
}
