//! The recurrence rule model (the RFC 5545 `RRULE` subset Exchange and the calendar clients use) and its
//! expansion into local dates.

use crate::error::{Error, Result};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};
use ex_pim::Weekday;
use std::collections::BTreeSet;

use crate::tz::days_in_month;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl Freq {
    pub fn name(self) -> &'static str {
        match self {
            Freq::Daily => "DAILY",
            Freq::Weekly => "WEEKLY",
            Freq::Monthly => "MONTHLY",
            Freq::Yearly => "YEARLY",
        }
    }
}

/// `BYDAY` entry: `nth` 0 means every such weekday, 1..=53 the n-th, negative counted from the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByDay {
    pub nth: i8,
    pub weekday: Weekday,
}

/// End of a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    /// A calendar date: every occurrence on or before that local day.
    Date(NaiveDate),
    /// Floating local date-time.
    Local(NaiveDateTime),
    /// An instant.
    Utc(DateTime<Utc>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RRule {
    pub freq: Freq,
    pub interval: u32,
    pub count: Option<u32>,
    pub until: Option<Until>,
    pub by_day: Vec<ByDay>,
    /// 1..=31 or -31..=-1.
    pub by_month_day: Vec<i8>,
    pub by_month: Vec<u8>,
    pub by_set_pos: Vec<i16>,
    pub wkst: Weekday,
    /// Exchange semantics for day-of-month patterns: a day that does not exist in a month (the 31st, Feb 29)
    /// falls on the last day of that month. RFC 5545 skips such months; rules parsed from iCalendar text use
    /// the RFC behaviour.
    pub clamp: bool,
}

impl RRule {
    pub fn new(freq: Freq) -> RRule {
        RRule { freq, interval: 1, count: None, until: None, by_day: vec![], by_month_day: vec![], by_month: vec![], by_set_pos: vec![], wkst: Weekday::Monday, clamp: false }
    }
}

pub(crate) fn weekday_of(d: NaiveDate) -> Weekday {
    ex_pim::ALL_DAYS[d.weekday().num_days_from_sunday() as usize]
}

fn start_of_week(d: NaiveDate, wkst: Weekday) -> NaiveDate {
    let back = (weekday_of(d) as i64 - wkst as i64).rem_euclid(7);
    d - Duration::days(back)
}

fn weekday_code(w: Weekday) -> &'static str {
    ["SU", "MO", "TU", "WE", "TH", "FR", "SA"][w as usize]
}

fn parse_weekday(s: &str) -> Option<Weekday> {
    ["SU", "MO", "TU", "WE", "TH", "FR", "SA"].iter().position(|c| c.eq_ignore_ascii_case(s)).map(|i| ex_pim::ALL_DAYS[i])
}

fn add_months(y: i32, m: u32, n: i64) -> (i32, u32) {
    let total = i64::from(y) * 12 + i64::from(m) - 1 + n;
    (total.div_euclid(12) as i32, total.rem_euclid(12) as u32 + 1)
}

/// Dates of weekday `wd` within `[from, to]` (inclusive), selected by `nth`.
fn weekday_dates(from: NaiveDate, to: NaiveDate, nth: i8, wd: Weekday) -> Vec<NaiveDate> {
    let first_off = (wd as i64 - weekday_of(from) as i64).rem_euclid(7);
    let mut all = vec![];
    let mut d = from + Duration::days(first_off);
    while d <= to {
        all.push(d);
        d += Duration::days(7);
    }
    match nth {
        0 => all,
        n if n > 0 => all.get(n as usize - 1).copied().into_iter().collect(),
        n => {
            let i = all.len() as i64 + i64::from(n);
            if i >= 0 { all.get(i as usize).copied().into_iter().collect() } else { vec![] }
        }
    }
}

impl RRule {
    fn month_dates(&self, y: i32, m: u32, start_day: u32) -> Vec<NaiveDate> {
        let dim = days_in_month(y, m);
        let first = NaiveDate::from_ymd_opt(y, m, 1).unwrap();
        let last = NaiveDate::from_ymd_opt(y, m, dim).unwrap();
        let mut by_md: Option<BTreeSet<NaiveDate>> = None;
        if !self.by_month_day.is_empty() {
            let mut s = BTreeSet::new();
            for md in &self.by_month_day {
                let day = if *md > 0 { u32::try_from(*md).unwrap_or(0) } else { (dim as i64 + 1 + i64::from(*md)).max(0) as u32 };
                let day = if day > dim && *md > 0 && self.clamp { dim } else { day };
                if (1..=dim).contains(&day) {
                    s.insert(NaiveDate::from_ymd_opt(y, m, day).unwrap());
                }
            }
            by_md = Some(s);
        }
        let mut by_wd: Option<BTreeSet<NaiveDate>> = None;
        if !self.by_day.is_empty() {
            let mut s = BTreeSet::new();
            for b in &self.by_day {
                s.extend(weekday_dates(first, last, b.nth, b.weekday));
            }
            by_wd = Some(s);
        }
        let set: BTreeSet<NaiveDate> = match (by_md, by_wd) {
            (Some(a), Some(b)) => a.intersection(&b).copied().collect(),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => {
                let day = if start_day > dim { if self.clamp { dim } else { 0 } } else { start_day };
                if day == 0 { BTreeSet::new() } else { [NaiveDate::from_ymd_opt(y, m, day).unwrap()].into() }
            }
        };
        set.into_iter().collect()
    }

    fn apply_set_pos(&self, v: Vec<NaiveDate>) -> Vec<NaiveDate> {
        if self.by_set_pos.is_empty() {
            return v;
        }
        let mut out: BTreeSet<NaiveDate> = BTreeSet::new();
        for p in &self.by_set_pos {
            let i = if *p > 0 { i64::from(*p) - 1 } else { v.len() as i64 + i64::from(*p) };
            if i >= 0 && (i as usize) < v.len() {
                out.insert(v[i as usize]);
            }
        }
        out.into_iter().collect()
    }

    /// Candidate dates of period number `k` (0 is the period containing `start`), sorted, not yet cut at `start`.
    fn period_dates(&self, start: NaiveDate, k: i64) -> Vec<NaiveDate> {
        let step = i64::from(self.interval.max(1));
        let month_ok = |d: &NaiveDate| self.by_month.is_empty() || self.by_month.contains(&(d.month() as u8));
        match self.freq {
            Freq::Daily => {
                let d = start + Duration::days(k * step);
                let wd_ok = self.by_day.is_empty() || self.by_day.iter().any(|b| b.weekday == weekday_of(d));
                let md_ok = self.by_month_day.is_empty() || self.by_month_day.iter().any(|m| {
                    let dim = days_in_month(d.year(), d.month()) as i64;
                    let want = if *m > 0 { i64::from(*m) } else { dim + 1 + i64::from(*m) };
                    i64::from(d.day()) == want || (self.clamp && *m > 0 && i64::from(*m) > dim && i64::from(d.day()) == dim)
                });
                if month_ok(&d) && wd_ok && md_ok { vec![d] } else { vec![] }
            }
            Freq::Weekly => {
                let week0 = start_of_week(start, self.wkst) + Duration::days(7 * k * step);
                let wds: Vec<Weekday> = if self.by_day.is_empty() { vec![weekday_of(start)] } else { self.by_day.iter().map(|b| b.weekday).collect() };
                let mut v: Vec<NaiveDate> = (0..7).map(|i| week0 + Duration::days(i)).filter(|d| wds.contains(&weekday_of(*d)) && month_ok(d)).collect();
                v.sort();
                self.apply_set_pos(v)
            }
            Freq::Monthly => {
                let (y, m) = add_months(start.year(), start.month(), k * step);
                let v: Vec<NaiveDate> = self.month_dates(y, m, start.day()).into_iter().filter(month_ok).collect();
                self.apply_set_pos(v)
            }
            Freq::Yearly => {
                let y = start.year() + (k * step) as i32;
                let year_scope = self.by_month.is_empty() && !self.by_day.is_empty() && self.by_month_day.is_empty();
                let mut v: Vec<NaiveDate> = vec![];
                if year_scope {
                    let (f, l) = (NaiveDate::from_ymd_opt(y, 1, 1).unwrap(), NaiveDate::from_ymd_opt(y, 12, 31).unwrap());
                    for b in &self.by_day {
                        v.extend(weekday_dates(f, l, b.nth, b.weekday));
                    }
                } else {
                    let months: Vec<u32> = if self.by_month.is_empty() { vec![start.month()] } else { self.by_month.iter().map(|m| u32::from(*m)).collect() };
                    for m in months {
                        v.extend(self.month_dates(y, m, start.day()));
                    }
                }
                v.sort();
                v.dedup();
                self.apply_set_pos(v)
            }
        }
    }

    /// Index of the period containing `date` relative to the one containing `start`.
    fn period_index_of(&self, start: NaiveDate, date: NaiveDate) -> i64 {
        let step = i64::from(self.interval.max(1));
        let p = match self.freq {
            Freq::Daily => (date - start).num_days(),
            Freq::Weekly => (start_of_week(date, self.wkst) - start_of_week(start, self.wkst)).num_days() / 7,
            Freq::Monthly => (i64::from(date.year()) * 12 + i64::from(date.month())) - (i64::from(start.year()) * 12 + i64::from(start.month())),
            Freq::Yearly => i64::from(date.year() - start.year()),
        };
        p.div_euclid(step)
    }

    /// Local start times of the series in order: `start` is the first candidate time (date and time of day).
    /// `skip_to` lets a series without `COUNT` jump to the periods around a date (for windowed expansion).
    /// The iterator is lazy and stops at `COUNT` / `UNTIL` (the instant form of `UNTIL` needs `to_utc` to be
    /// compared by the caller, so only date and local forms end it here).
    pub fn iter_local(&self, start: NaiveDateTime, skip_to: Option<NaiveDate>) -> LocalIter<'_> {
        let k0 = match (skip_to, self.count) {
            (Some(d), None) if d > start.date() => (self.period_index_of(start.date(), d) - 1).max(0),
            _ => 0,
        };
        LocalIter { rule: self, start, k: k0, buf: Vec::new(), pos: 0, emitted: 0, empty_run: 0, done: false }
    }
}

pub struct LocalIter<'a> {
    rule: &'a RRule,
    start: NaiveDateTime,
    k: i64,
    buf: Vec<NaiveDate>,
    pos: usize,
    emitted: u32,
    empty_run: u32,
    done: bool,
}

const MAX_EMPTY_PERIODS: u32 = 12_000;

impl Iterator for LocalIter<'_> {
    type Item = NaiveDateTime;
    fn next(&mut self) -> Option<NaiveDateTime> {
        loop {
            if self.done {
                return None;
            }
            if let Some(c) = self.rule.count
                && self.emitted >= c
            {
                self.done = true;
                return None;
            }
            if self.pos < self.buf.len() {
                let d = self.buf[self.pos];
                self.pos += 1;
                let t = NaiveDateTime::new(d, self.start.time());
                match self.rule.until {
                    Some(Until::Date(u)) if d > u => {
                        self.done = true;
                        return None;
                    }
                    Some(Until::Local(u)) if t > u => {
                        self.done = true;
                        return None;
                    }
                    Some(Until::Utc(u)) if t > u.naive_utc() + Duration::hours(15) => {
                        // Safe cut: an instant at least 15 hours later cannot be reached by later local times.
                        self.done = true;
                        return None;
                    }
                    _ => {}
                }
                self.emitted += 1;
                return Some(t);
            }
            // Next period.
            let mut dates = self.rule.period_dates(self.start.date(), self.k);
            self.k += 1;
            if self.k > 1_000_000 {
                self.done = true;
                return None;
            }
            dates.retain(|d| *d >= self.start.date());
            if dates.is_empty() {
                self.empty_run += 1;
                if self.empty_run > MAX_EMPTY_PERIODS {
                    self.done = true;
                    return None;
                }
            } else {
                self.empty_run = 0;
            }
            self.buf = dates;
            self.pos = 0;
        }
    }
}

// ------------------------------------------------------------------------------------------------ text

fn parse_until(v: &str) -> Result<Until> {
    let v = v.trim();
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if v.len() == 8 && digits(v) {
        return Ok(Until::Date(NaiveDate::parse_from_str(v, "%Y%m%d").map_err(|_| Error::parse("bad UNTIL date"))?));
    }
    if let Some(head) = v.get(..15).filter(|_| v.as_bytes()[8] == b'T') {
        let local = NaiveDateTime::parse_from_str(head, "%Y%m%dT%H%M%S").map_err(|_| Error::parse("bad UNTIL date-time"))?;
        return Ok(if v.ends_with('Z') || v.ends_with('z') { Until::Utc(DateTime::from_naive_utc_and_offset(local, Utc)) } else { Until::Local(local) });
    }
    Err(Error::parse(format!("bad UNTIL value `{v}`")))
}

/// Parses the value of an `RRULE` property. Lenient about case, unknown parts and repeated parts; strict about
/// values that would make expansion wrong (`FREQ` other than DAILY/WEEKLY/MONTHLY/YEARLY, `BYWEEKNO`,
/// `BYYEARDAY`, ... are reported as [`Error::Unsupported`]).
pub fn parse_rrule(text: &str) -> Result<RRule> {
    let text = text.trim();
    let text = text.strip_prefix("RRULE:").or_else(|| text.strip_prefix("rrule:")).unwrap_or(text);
    let mut rule: Option<RRule> = None;
    let mut parts: Vec<(String, String)> = vec![];
    for p in text.split(';') {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        let (k, v) = p.split_once('=').ok_or_else(|| Error::parse(format!("bad RRULE part `{p}`")))?;
        parts.push((k.trim().to_ascii_uppercase(), v.trim().to_owned()));
    }
    for (k, v) in &parts {
        if k == "FREQ" {
            let f = match v.to_ascii_uppercase().as_str() {
                "DAILY" => Freq::Daily,
                "WEEKLY" => Freq::Weekly,
                "MONTHLY" => Freq::Monthly,
                "YEARLY" => Freq::Yearly,
                other => return Err(Error::unsupported(format!("RRULE FREQ={other}"))),
            };
            rule = Some(RRule::new(f));
        }
    }
    let mut r = rule.ok_or_else(|| Error::parse("RRULE without FREQ"))?;
    let nums = |v: &str| -> Result<Vec<i32>> { v.split(',').filter(|s| !s.trim().is_empty()).map(|s| s.trim().parse::<i32>().map_err(|_| Error::parse(format!("bad number `{s}` in RRULE")))).collect() };
    for (k, v) in &parts {
        match k.as_str() {
            "FREQ" => {}
            "INTERVAL" => r.interval = v.parse::<u32>().map_err(|_| Error::parse("bad INTERVAL"))?.clamp(1, 1_000_000),
            "COUNT" => r.count = Some(v.parse::<u32>().map_err(|_| Error::parse("bad COUNT"))?),
            "UNTIL" => r.until = Some(parse_until(v)?),
            "BYDAY" => {
                for e in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if e.len() < 2 || !e.is_char_boundary(e.len() - 2) {
                        return Err(Error::parse(format!("bad BYDAY `{e}`")));
                    }
                    let (n, d) = e.split_at(e.len() - 2);
                    let weekday = parse_weekday(d).ok_or_else(|| Error::parse(format!("bad BYDAY `{e}`")))?;
                    let nth: i32 = if n.is_empty() { 0 } else { n.parse().map_err(|_| Error::parse(format!("bad BYDAY `{e}`")))? };
                    if !(-53..=53).contains(&nth) {
                        return Err(Error::parse(format!("bad BYDAY `{e}`")));
                    }
                    r.by_day.push(ByDay { nth: nth as i8, weekday });
                }
            }
            "BYMONTHDAY" => {
                for n in nums(v)? {
                    if n == 0 || !(-31..=31).contains(&n) {
                        return Err(Error::parse("bad BYMONTHDAY"));
                    }
                    r.by_month_day.push(n as i8);
                }
            }
            "BYMONTH" => {
                for n in nums(v)? {
                    if !(1..=12).contains(&n) {
                        return Err(Error::parse("bad BYMONTH"));
                    }
                    r.by_month.push(n as u8);
                }
            }
            "BYSETPOS" => {
                for n in nums(v)? {
                    if n == 0 || !(-366..=366).contains(&n) {
                        return Err(Error::parse("bad BYSETPOS"));
                    }
                    r.by_set_pos.push(n as i16);
                }
            }
            "WKST" => r.wkst = parse_weekday(v).ok_or_else(|| Error::parse("bad WKST"))?,
            "BYWEEKNO" | "BYYEARDAY" => return Err(Error::unsupported(format!("RRULE {k}"))),
            // BYHOUR / BYMINUTE / BYSECOND on a daily-or-longer rule restate the start time; ignore them.
            _ => {}
        }
    }
    if r.count.is_some() && r.until.is_some() {
        // Invalid per RFC; Outlook never writes it. COUNT wins.
        r.until = None;
    }
    Ok(r)
}

impl RRule {
    /// `RRULE` value text. `dtstart_is_date`: DTSTART is a DATE (all-day); `zone_to_utc` converts a local end of
    /// day to the UTC instant `UNTIL` needs when DTSTART has a time.
    pub fn to_text(&self, dtstart_is_date: bool, until_utc: impl Fn(NaiveDateTime) -> DateTime<Utc>) -> String {
        self.to_text_at(None, dtstart_is_date, until_utc)
    }

    /// Like [`RRule::to_text`]; `start` is the local start of the series: an end *date* becomes that day at the
    /// start's time of day.
    pub fn to_text_at(&self, start: Option<NaiveDateTime>, dtstart_is_date: bool, until_utc: impl Fn(NaiveDateTime) -> DateTime<Utc>) -> String {
        let mut s = format!("FREQ={}", self.freq.name());
        if let Some(u) = self.until {
            let end_of_day = chrono::NaiveTime::from_hms_opt(23, 59, 59).unwrap();
            let v = match (u, dtstart_is_date) {
                (Until::Date(d), true) => d.format("%Y%m%d").to_string(),
                (Until::Date(d), false) => until_utc(d.and_time(start.map_or(end_of_day, |s| s.time()))).format("%Y%m%dT%H%M%SZ").to_string(),
                (Until::Local(l), true) => l.format("%Y%m%d").to_string(),
                (Until::Local(l), false) => until_utc(l).format("%Y%m%dT%H%M%SZ").to_string(),
                (Until::Utc(t), true) => t.format("%Y%m%d").to_string(),
                (Until::Utc(t), false) => t.format("%Y%m%dT%H%M%SZ").to_string(),
            };
            s += &format!(";UNTIL={v}");
        }
        if let Some(c) = self.count {
            s += &format!(";COUNT={c}");
        }
        s += &format!(";INTERVAL={}", self.interval);
        let join = |v: Vec<String>| v.join(",");
        if !self.by_day.is_empty() {
            s += &format!(";BYDAY={}", join(self.by_day.iter().map(|b| if b.nth == 0 { weekday_code(b.weekday).to_owned() } else { format!("{}{}", b.nth, weekday_code(b.weekday)) }).collect()));
        }
        if !self.by_month_day.is_empty() {
            s += &format!(";BYMONTHDAY={}", join(self.by_month_day.iter().map(|m| m.to_string()).collect()));
        }
        if !self.by_month.is_empty() {
            s += &format!(";BYMONTH={}", join(self.by_month.iter().map(|m| m.to_string()).collect()));
        }
        if !self.by_set_pos.is_empty() {
            s += &format!(";BYSETPOS={}", join(self.by_set_pos.iter().map(|m| m.to_string()).collect()));
        }
        if self.freq == Freq::Weekly {
            s += &format!(";WKST={}", weekday_code(self.wkst));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn until_with_multibyte_text_at_the_cut_is_an_error_not_a_panic() {
        for v in ["20260101T12000\u{e9}", "20260101T1200\u{feff}0", "20260101T120\u{1f600}0", "20260101T12\u{4e2d}\u{6587}00"] {
            assert!(parse_rrule(&format!("FREQ=DAILY;UNTIL={v}")).is_err(), "{v}");
        }
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }
    fn at(y: i32, m: u32, day: u32, h: u32) -> NaiveDateTime {
        d(y, m, day).and_hms_opt(h, 0, 0).unwrap()
    }
    fn take(r: &RRule, start: NaiveDateTime, n: usize) -> Vec<NaiveDate> {
        r.iter_local(start, None).take(n).map(|t| t.date()).collect()
    }

    #[test]
    fn parses_and_formats() {
        let r = parse_rrule("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE,FR;UNTIL=20261231T000000Z;WKST=SU").unwrap();
        assert_eq!(r.freq, Freq::Weekly);
        assert_eq!(r.interval, 2);
        assert_eq!(r.by_day.len(), 3);
        assert_eq!(r.wkst, Weekday::Sunday);
        assert!(matches!(r.until, Some(Until::Utc(_))));
        let t = r.to_text(false, |l| DateTime::from_naive_utc_and_offset(l, Utc));
        assert_eq!(t, "FREQ=WEEKLY;UNTIL=20261231T000000Z;INTERVAL=2;BYDAY=MO,WE,FR;WKST=SU");
        let r = parse_rrule("rrule:freq=monthly;byday=-1fr;count=5;x-foo=bar").unwrap();
        assert_eq!(r.by_day, vec![ByDay { nth: -1, weekday: Weekday::Friday }]);
        assert_eq!(r.count, Some(5));
        assert!(parse_rrule("FREQ=HOURLY").is_err());
        assert!(parse_rrule("INTERVAL=2").is_err());
        assert!(parse_rrule("FREQ=DAILY;BYDAY=XX").is_err());
        assert!(parse_rrule("FREQ=DAILY;BYMONTHDAY=0").is_err());
        assert!(parse_rrule("FREQ=YEARLY;BYWEEKNO=3").is_err());
        assert!(parse_rrule("FREQ=DAILY;UNTIL=garbage").is_err());
        assert!(parse_rrule("FREQ=DAILY;BYDAY=é").is_err());
        assert_eq!(parse_rrule("FREQ=DAILY;UNTIL=20260105").unwrap().until, Some(Until::Date(d(2026, 1, 5))));
    }

    #[test]
    fn daily_weekly_expand() {
        let mut r = RRule::new(Freq::Daily);
        r.interval = 3;
        r.count = Some(4);
        assert_eq!(take(&r, at(2026, 1, 30, 9), 10), vec![d(2026, 1, 30), d(2026, 2, 2), d(2026, 2, 5), d(2026, 2, 8)]);
        let mut w = RRule::new(Freq::Weekly);
        w.by_day = vec![ByDay { nth: 0, weekday: Weekday::Monday }, ByDay { nth: 0, weekday: Weekday::Thursday }];
        // Starts on a Wednesday: first hit is the Thursday.
        assert_eq!(take(&w, at(2026, 12, 2, 9), 4), vec![d(2026, 12, 3), d(2026, 12, 7), d(2026, 12, 10), d(2026, 12, 14)]);
        // Every second week, week starting Sunday: Sun Dec 6 week.
        w.interval = 2;
        w.wkst = Weekday::Sunday;
        w.by_day = vec![ByDay { nth: 0, weekday: Weekday::Sunday }, ByDay { nth: 0, weekday: Weekday::Tuesday }];
        assert_eq!(take(&w, at(2026, 12, 6, 9), 4), vec![d(2026, 12, 6), d(2026, 12, 8), d(2026, 12, 20), d(2026, 12, 22)]);
    }

    #[test]
    fn monthly_patterns() {
        // Last Friday of the month.
        let mut r = RRule::new(Freq::Monthly);
        r.by_day = vec![ByDay { nth: -1, weekday: Weekday::Friday }];
        assert_eq!(take(&r, at(2026, 1, 30, 9), 4), vec![d(2026, 1, 30), d(2026, 2, 27), d(2026, 3, 27), d(2026, 4, 24)]);
        // Fourth Thursday.
        r.by_day = vec![ByDay { nth: 4, weekday: Weekday::Thursday }];
        assert_eq!(take(&r, at(2026, 11, 26, 9), 3), vec![d(2026, 11, 26), d(2026, 12, 24), d(2027, 1, 28)]);
        // 31st: RFC skips short months, Exchange clamps.
        let mut r = RRule::new(Freq::Monthly);
        r.by_month_day = vec![31];
        assert_eq!(take(&r, at(2026, 1, 31, 9), 4), vec![d(2026, 1, 31), d(2026, 3, 31), d(2026, 5, 31), d(2026, 7, 31)]);
        r.clamp = true;
        assert_eq!(take(&r, at(2026, 1, 31, 9), 4), vec![d(2026, 1, 31), d(2026, 2, 28), d(2026, 3, 31), d(2026, 4, 30)]);
        // First weekday of the month (BYSETPOS).
        let mut r = RRule::new(Freq::Monthly);
        r.by_day = ex_pim::WEEKDAYS.iter().map(|w| ByDay { nth: 0, weekday: *w }).collect();
        r.by_set_pos = vec![1];
        assert_eq!(take(&r, at(2026, 8, 3, 9), 3), vec![d(2026, 8, 3), d(2026, 9, 1), d(2026, 10, 1)]);
        // Last day of month.
        let mut r = RRule::new(Freq::Monthly);
        r.by_month_day = vec![-1];
        assert_eq!(take(&r, at(2026, 1, 31, 9), 3), vec![d(2026, 1, 31), d(2026, 2, 28), d(2026, 3, 31)]);
        // Interval 3 relative to the start month.
        let mut r = RRule::new(Freq::Monthly);
        r.interval = 3;
        assert_eq!(take(&r, at(2026, 11, 15, 9), 3), vec![d(2026, 11, 15), d(2027, 2, 15), d(2027, 5, 15)]);
    }

    #[test]
    fn yearly_patterns() {
        // Feb 29: RFC skips non-leap years, Exchange uses Feb 28.
        let mut r = RRule::new(Freq::Yearly);
        r.by_month = vec![2];
        r.by_month_day = vec![29];
        assert_eq!(take(&r, at(2024, 2, 29, 9), 3), vec![d(2024, 2, 29), d(2028, 2, 29), d(2032, 2, 29)]);
        r.clamp = true;
        assert_eq!(take(&r, at(2024, 2, 29, 9), 4), vec![d(2024, 2, 29), d(2025, 2, 28), d(2026, 2, 28), d(2027, 2, 28)]);
        // Without BYxxx: the start date.
        let r = RRule::new(Freq::Yearly);
        assert_eq!(take(&r, at(2024, 2, 29, 9), 2), vec![d(2024, 2, 29), d(2028, 2, 29)]);
        // Last Sunday of October.
        let mut r = RRule::new(Freq::Yearly);
        r.by_month = vec![10];
        r.by_day = vec![ByDay { nth: -1, weekday: Weekday::Sunday }];
        assert_eq!(take(&r, at(2026, 10, 25, 3), 3), vec![d(2026, 10, 25), d(2027, 10, 31), d(2028, 10, 29)]);
        // 20th Monday of the year.
        let mut r = RRule::new(Freq::Yearly);
        r.by_day = vec![ByDay { nth: 20, weekday: Weekday::Monday }];
        assert_eq!(take(&r, at(2026, 5, 18, 9), 2), vec![d(2026, 5, 18), d(2027, 5, 17)]);
    }

    #[test]
    fn count_until_and_skip() {
        let mut r = RRule::new(Freq::Daily);
        r.until = Some(Until::Date(d(2026, 1, 3)));
        assert_eq!(take(&r, at(2026, 1, 1, 9), 10).len(), 3);
        let mut r = RRule::new(Freq::Weekly);
        r.by_day = vec![ByDay { nth: 0, weekday: Weekday::Tuesday }];
        // Jump far ahead without iterating the whole history.
        let t: Vec<_> = r.iter_local(at(2000, 1, 4, 9), Some(d(2026, 12, 1))).take(2).collect();
        assert_eq!(t[0].date(), d(2026, 11, 24));
        assert_eq!(weekday_of(t[0].date()), Weekday::Tuesday);
        // Impossible rule terminates.
        let mut r = RRule::new(Freq::Yearly);
        r.by_month = vec![2];
        r.by_month_day = vec![30];
        assert_eq!(r.iter_local(at(2026, 2, 28, 9), None).count(), 0);
    }
}
