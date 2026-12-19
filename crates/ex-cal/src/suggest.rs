//! Meeting time suggestions: a port of Exchange's `MeetingSuggester` (Microsoft.Exchange.InfoWorker.Common.MeetingSuggestions:
//! `MeetingSuggester`, `SuggestionDayResult`, `Suggestion`, `AttendeeData`, `AttendeeWorkHours`), the engine behind EWS
//! `GetUserAvailability`'s `SuggestionsViewOptions`. Pure: the callers supply every attendee's merged free/busy and working hours.
//!
//! Quirks of the original are kept: a mailbox without working hours has every slot as working time (`AttendeeWorkHours(null)`),
//! work time is judged by the organizer only, a meeting of `n` minutes checks `n / 30` slots, slots before now are not offered
//! and a conflict of an attendee that excludes conflicts rates -1 (dropped unless the quality filter is Poor).

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Timelike, Utc};
use std::sync::Arc;

/// Slots of the free/busy data and of the suggestions (`ConfigOptions.FreeBusyInterval` / `SuggestionInterval`).
pub const SLOT: i64 = 30;

/// `BusyType` (the order is the original's: the strongest is the largest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Busy {
    Free = 0,
    Tentative = 1,
    Busy = 2,
    Oof = 3,
    WorkingElsewhere = 4,
    NoData = 5,
}

impl Busy {
    fn from_digit(c: u8) -> Busy {
        match c {
            b'0' => Busy::Free,
            b'1' => Busy::Tentative,
            b'2' => Busy::Busy,
            b'3' => Busy::Oof,
            b'4' => Busy::WorkingElsewhere,
            _ => Busy::NoData,
        }
    }
}

/// `MeetingAttendeeType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Organizer,
    Required,
    Optional,
    Room,
    Resource,
}

/// `SuggestionQuality` (Excellent is the best and the smallest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Quality {
    Excellent,
    Good,
    Fair,
    Poor,
}

/// A mailbox's working hours as the suggestions use them (`AttendeeWorkHours`).
#[derive(Clone)]
pub struct WorkHours {
    /// Bit 0 Sunday .. bit 6 Saturday.
    days: u8,
    start: i64,
    end: i64,
    to_local: Arc<dyn Fn(DateTime<Utc>) -> NaiveDateTime + Send + Sync>,
    inconvenience: [u8; 48],
}

impl std::fmt::Debug for WorkHours {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WorkHours({:07b} {}-{})", self.days, self.start, self.end)
    }
}

impl WorkHours {
    /// `AttendeeWorkHours(WorkingHours)`: days (bit 0 Sunday), minutes after midnight in the zone `to_local` converts to. `None`
    /// when the hours are invalid (the original then uses [`WorkHours::unrestricted`]).
    pub fn new(days: u8, start_minutes: u16, end_minutes: u16, to_local: Arc<dyn Fn(DateTime<Utc>) -> NaiveDateTime + Send + Sync>) -> Option<WorkHours> {
        if start_minutes > 1440 || end_minutes > 1440 || start_minutes > end_minutes || start_minutes == 1440 {
            return None;
        }
        let mut w = WorkHours { days: days & 0x7F, start: i64::from(start_minutes), end: i64::from(end_minutes), to_local, inconvenience: [0; 48] };
        w.calculate_inconvenience();
        Some(w)
    }

    /// `AttendeeWorkHours(null)`: start = end = 0 on every day, so every time is working time.
    pub fn unrestricted() -> WorkHours {
        let mut w = WorkHours { days: 0x7F, start: 0, end: 0, to_local: Arc::new(|t| t.naive_utc()), inconvenience: [0; 48] };
        w.calculate_inconvenience();
        w
    }

    fn is_work_day(&self, d: NaiveDate) -> bool {
        self.days & (1 << d.weekday().num_days_from_sunday()) != 0
    }

    /// `AttendeeWorkHours.IsWorkTime`.
    pub fn is_work_time(&self, start: DateTime<Utc>, end: DateTime<Utc>) -> bool {
        let (s, e) = ((self.to_local)(start), (self.to_local)(end));
        if !self.is_work_day(s.date()) {
            return false;
        }
        // Times of day in seconds, as `TimeSpan` compares them.
        let (ss, es) = (i64::from(s.time().num_seconds_from_midnight()), i64::from(e.time().num_seconds_from_midnight()));
        if self.start == self.end && self.is_work_day(e.date()) {
            return true;
        }
        ss >= self.start * 60 && s.date().weekday() == e.date().weekday() && es <= self.end * 60
    }

    /// `AttendeeWorkHours.GetConvenience`: the largest inconvenience of the half hours the meeting covers.
    pub fn convenience(&self, start: DateTime<Utc>, duration: i64) -> i32 {
        let l = (self.to_local)(start);
        let first = i64::from(l.hour()) * 2 + i64::from(l.minute()) / 30;
        let mut last = first + duration / 30 - 1;
        let mut max = 0i32;
        let mut i = first;
        // The original wraps `i` and `last` together when `i` passes midnight (and keeps going until `i` passes `last`).
        while i <= last {
            if i >= 48 {
                last -= 48;
                i -= 48;
            }
            max = max.max(i32::from(self.inconvenience[i as usize]));
            i += 1;
        }
        max
    }

    /// `AttendeeWorkHours.CalculateWorkDayInconvenience`: 0 inside the hours, rising by one per half hour away from them to the
    /// middle of the night and falling again.
    fn calculate_inconvenience(&mut self) {
        let (start, end) = (self.start, self.end);
        let first = start / 60 * 2 + start % 60 / 30;
        let last = end / 60 * 2 - 1 + end % 60 / 30;
        let away = 48 - (last - first + 1);
        let half = (away + 1) / 2;
        let mut v = [0u8; 48];
        let mut up = 1i64;
        let mut down = if away % 2 == 0 { half } else { half - 1 };
        let mut n = last + 1;
        let mut idx = n.rem_euclid(48);
        // `idx != first` can only end when `first` is a slot index; the original has no guard for a start at 24:00 (refused above).
        let mut guard = 0;
        while idx != first && guard < 96 {
            if up <= half {
                v[idx as usize] = up as u8;
                up += 1;
            } else {
                v[idx as usize] = down.clamp(0, 255) as u8;
                down -= 1;
            }
            n += 1;
            idx = n.rem_euclid(48);
            guard += 1;
        }
        self.inconvenience = v;
    }
}

/// One attendee: type, the merged free/busy and working hours.
#[derive(Debug, Clone)]
pub struct Attendee {
    pub kind: Kind,
    pub exclude_conflict: bool,
    /// One digit per [`SLOT`] from the window's start (`0` free .. `5` no data); shorter than the window means no data after it.
    pub merged: String,
    pub work: WorkHours,
}

impl Attendee {
    fn busy_range(&self, window_start: DateTime<Utc>, start: DateTime<Utc>, duration: i64) -> Vec<Busy> {
        let first = (start - window_start).num_minutes() / SLOT;
        let n = (duration / SLOT).max(0);
        let digits = self.merged.as_bytes();
        (0..n)
            .map(|i| {
                let k = first + i;
                if k < 0 || k as usize >= digits.len() { Busy::NoData } else { Busy::from_digit(digits[k as usize]) }
            })
            .collect()
    }

    fn busy_type(&self, window_start: DateTime<Utc>, start: DateTime<Utc>, duration: i64) -> Busy {
        self.busy_range(window_start, start, duration).into_iter().fold(Busy::Free, Busy::max)
    }
}

/// `SuggestionsViewOptions` (the defaults are those of `SuggestionsViewOptions.Init`).
#[derive(Debug, Clone)]
pub struct Options {
    pub good_threshold: i64,
    pub max_results_per_day: usize,
    pub max_non_work_results_per_day: usize,
    pub min_quality: Quality,
    /// Minutes.
    pub meeting_duration: i64,
}

impl Default for Options {
    fn default() -> Self {
        Options { good_threshold: 25, max_results_per_day: 24, max_non_work_results_per_day: 0, min_quality: Quality::Fair, meeting_duration: 60 }
    }
}

impl Options {
    /// `SuggestionsViewOptions.Validate`.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(1..=49).contains(&self.good_threshold) {
            return Err("GoodThreshold must be between 1 and 49.");
        }
        if self.max_results_per_day > 48 {
            return Err("MaximumResultsByDay must be between 0 and 48.");
        }
        if self.max_non_work_results_per_day > 48 {
            return Err("MaximumNonWorkHourResultsByDay must be between 0 and 48.");
        }
        if self.meeting_duration < 30 {
            return Err("The meeting duration must be at least 30 minutes.");
        }
        if self.meeting_duration > 1440 {
            return Err("The meeting duration must be at most 1440 minutes.");
        }
        Ok(())
    }
}

/// One suggested start (`Suggestion`).
#[derive(Debug, Clone)]
pub struct Suggestion {
    pub start: DateTime<Utc>,
    pub is_work_time: bool,
    pub quality: Quality,
    /// `TimeSlotRating`: smaller is better, -1 when an attendee that excludes conflicts is busy.
    pub rating: i64,
    pub weighted_pct_req_conflicts: f64,
    /// The busy type of every attendee, in the order given.
    pub busy: Vec<Busy>,
}

/// One day of suggestions (`SuggestionDayResult`).
#[derive(Debug, Clone)]
pub struct DayResult {
    /// The day in the request's time zone.
    pub date: NaiveDate,
    pub quality: Quality,
    pub suggestions: Vec<Suggestion>,
}

fn conflict_value(b: Busy) -> f64 {
    match b {
        Busy::Tentative | Busy::NoData => 0.5,
        Busy::Busy | Busy::Oof => 1.0,
        _ => 0.0,
    }
}

#[derive(Default)]
struct Acc {
    exclude_conflict: bool,
    req_conflict_count: i64,
    opt_conflict_count: i64,
    room_count: i64,
    rooms_available: i64,
    rooms_requested: bool,
    strongest_req: i64,
    strongest_opt: i64,
    weighted_req: f64,
    sum_front: f64,
    min_front: f64,
    convenience_sum: i64,
    convenience_max: i64,
    opt_overlap: f64,
}

/// `Suggestion(...)`: rates a meeting at `start` of `duration` minutes for the attendees.
fn suggestion(start: DateTime<Utc>, duration: i64, window_start: DateTime<Utc>, attendees: &[Attendee], o: &Options) -> Suggestion {
    let end = start + Duration::minutes(duration);
    let mut a = Acc { min_front: 1.0, ..Default::default() };
    let mut required = attendees.iter().filter(|x| matches!(x.kind, Kind::Organizer | Kind::Required)).count() as f64;
    let mut optional = attendees.iter().filter(|x| x.kind == Kind::Optional).count() as f64;
    let mut is_work_time = true;
    let mut room_all_exclude = true;
    let mut busy = Vec::with_capacity(attendees.len());
    for at in attendees {
        let b = at.busy_type(window_start, start, duration);
        busy.push(b);
        match at.kind {
            Kind::Organizer | Kind::Required => {
                required_availability(&mut a, &mut required, at, b, window_start, start, duration);
                if b != Busy::NoData {
                    a.exclude_conflict |= at.exclude_conflict;
                }
            }
            Kind::Optional => {
                if b == Busy::NoData {
                    optional -= 1.0;
                } else if b != Busy::Free {
                    a.strongest_opt = a.strongest_opt.max(b as i64);
                    a.opt_conflict_count += 1;
                    for r in at.busy_range(window_start, start, duration) {
                        if r != Busy::Free {
                            a.opt_overlap += SLOT as f64 / duration as f64;
                        }
                    }
                }
            }
            Kind::Room => {
                if b != Busy::NoData {
                    a.rooms_requested = true;
                    a.room_count += 1;
                    if b == Busy::Free {
                        a.rooms_available += 1;
                    }
                    room_all_exclude &= at.exclude_conflict;
                }
            }
            Kind::Resource => {}
        }
        if at.kind == Kind::Organizer {
            is_work_time = at.work.is_work_time(start, end);
        }
    }
    if a.rooms_requested {
        a.exclude_conflict |= room_all_exclude;
    }
    let (sum_pct_front, weighted_pct_req) = if required != 0.0 { (a.sum_front / required, a.weighted_req / required) } else { (0.0, 1.0) };
    let (pct_opt_conflicts, pct_opt_overlap) = if optional != 0.0 { (a.opt_conflict_count as f64 / optional, a.opt_overlap / optional) } else { (0.0, 0.0) };
    let rating = if a.req_conflict_count > 0 && a.exclude_conflict {
        -1
    } else {
        let mut n: i64 = 0;
        n += ((weighted_pct_req * 100.0).round() as i64) << 56;
        n += a.strongest_req << 53;
        n += (((1.0 - a.min_front) * 100.0).round() as i64) << 46;
        n += (((1.0 - sum_pct_front) * 100.0).round() as i64) << 39;
        if a.rooms_requested && a.rooms_available == 0 {
            n += 274_877_906_944;
        }
        n += a.convenience_max << 32;
        n += a.convenience_sum << 24;
        n += ((pct_opt_conflicts * 100.0).round() as i64) << 17;
        n += a.strongest_opt << 14;
        n + (((pct_opt_overlap * 100.0).round() as i64) << 7)
    };
    let quality = if weighted_pct_req == 0.0 {
        Quality::Excellent
    } else if weighted_pct_req * 100.0 >= 50.0 {
        Quality::Poor
    } else if weighted_pct_req * 100.0 <= o.good_threshold as f64 {
        Quality::Good
    } else {
        Quality::Fair
    };
    Suggestion { start, is_work_time, quality, rating, weighted_pct_req_conflicts: weighted_pct_req, busy }
}

/// `Suggestion.SetRequiredAttendeeAvailability` (and `SetConvenience`).
fn required_availability(a: &mut Acc, required: &mut f64, at: &Attendee, b: Busy, window_start: DateTime<Utc>, start: DateTime<Utc>, duration: i64) {
    if b == Busy::NoData {
        *required -= 1.0;
        return;
    }
    a.strongest_req = a.strongest_req.max(b as i64);
    if b != Busy::Free {
        a.req_conflict_count += 1;
    }
    let c = i64::from(at.work.convenience(start, duration));
    a.convenience_max = a.convenience_max.max(c);
    a.convenience_sum = (a.convenience_sum + c).min(256);
    let slots = duration / SLOT;
    if slots <= 0 {
        return;
    }
    let (mut free_front, mut conflicted) = (0i64, 0i64);
    let mut weighted = 0.0;
    let mut t = start;
    for r in at.busy_range(window_start, start, duration) {
        let next = t + Duration::minutes(SLOT);
        if r != Busy::Free {
            weighted += conflict_value(r);
            conflicted += 1;
        } else if !at.work.is_work_time(t, next) {
            weighted += 0.25;
            conflicted += 1;
        } else if conflicted == 0 {
            free_front += 1;
        }
        t = next;
    }
    a.sum_front += free_front as f64 / slots as f64;
    let pct = free_front as f64 / slots as f64;
    if pct < a.min_front {
        a.min_front = pct;
    }
    a.weighted_req += weighted / slots as f64;
}

/// `SuggestionDayResult.FilterSuggestions`.
fn filter(list: &mut Vec<Suggestion>, o: &Options, current: Option<DateTime<Utc>>) {
    list.retain(|s| Some(s.start) == current || !((s.rating == -1 || s.quality > o.min_quality) && o.min_quality != Quality::Poor));
    list.sort_by(|x, y| {
        if Some(x.start) == current && Some(y.start) != current {
            return std::cmp::Ordering::Less;
        }
        if Some(y.start) == current && Some(x.start) != current {
            return std::cmp::Ordering::Greater;
        }
        x.rating.cmp(&y.rating).then(x.start.cmp(&y.start))
    });
    let mut non_work = 0;
    let mut i = 0;
    while i < list.len() {
        if !list[i].is_work_time {
            if non_work >= o.max_non_work_results_per_day {
                list.remove(i);
                continue;
            }
            non_work += 1;
        }
        i += 1;
    }
    list.truncate(o.max_results_per_day);
}

/// `MeetingSuggester.GetSuggestionsByDateRange`: the suggestions of every day of `[window_start, window_end)` in the zone
/// (`day_start` / `next_day` give the UTC instants of a local date's midnights). `window_start` is also where every attendee's
/// merged free/busy starts. Slots that began before `now` are not offered, except `current` (the meeting being moved).
#[allow(clippy::too_many_arguments)]
pub fn suggest(
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    first_day: NaiveDate,
    day_start: &dyn Fn(NaiveDate) -> DateTime<Utc>,
    attendees: &[Attendee],
    o: &Options,
    now: DateTime<Utc>,
    current: Option<DateTime<Utc>>,
) -> Vec<DayResult> {
    let mut out = Vec::new();
    let mut date = first_day;
    while day_start(date) < window_end && out.len() < 400 {
        let (from, to) = (day_start(date), day_start(date + Duration::days(1)));
        let mut list = Vec::new();
        let mut t = from;
        while t < to {
            if t >= now || Some(t) == current {
                list.push(suggestion(t, o.meeting_duration, window_start, attendees, o));
            }
            t += Duration::minutes(SLOT);
        }
        filter(&mut list, o, current);
        let quality = list.iter().map(|s| s.quality).min().map_or(Quality::Poor, |m| m.min(Quality::Poor));
        out.push(DayResult { date, quality, suggestions: list });
        date += Duration::days(1);
    }
    out
}
