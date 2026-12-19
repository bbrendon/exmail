//! The MAPI recurrence blob (`PidLidAppointmentRecur`, MS-OXOCAL `AppointmentRecurrencePattern`): reader, writer
//! and the mapping to and from the `ex-pim` model.
//!
//! Validation order, limits and defaults follow
//! those methods (every failure is a `RecurrenceFormatException` there, an [`Error`] here).
//!
//! All times in the blob are wall-clock minutes since 1601-01-01 in the time zone the recurrence was created in
//! (`PidLidAppointmentTimeZoneDefinitionRecur`); the types here keep them as local [`NaiveDateTime`]s and only
//! [`Blob::from_item`] / [`Blob::apply_to_item`] use a [`Zone`].
//!
//! Not handled (the model cannot express them): regenerating patterns (tasks only) and non-Gregorian calendars
//! (Hijri, Hebrew, lunar). The reader parses the Hijri and other calendar types, [`Blob::apply_to_item`] refuses
//! them with [`Error::Unsupported`], so the caller keeps the raw blob.

use crate::error::{Error, Result};
use crate::recur::{Until, rule_from_pim};
use crate::series::all_day_date;
use crate::tz::Zone;
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};
use ex_pim::{BusyStatus, CalendarException, CalendarItem, Recurrence, RecurrencePattern, RecurrenceRange, Weekday};

const MIN_START: (i32, u32, u32) = (1601, 4, 1);
const MAX_END: (i32, u32, u32) = (4500, 9, 1);
const RTIME_MAX: i32 = 1_525_252_320;
/// The end date written for a series without end.
const NO_END_RTIME: i32 = 1_525_252_319;
const MAX_INTERVAL: i64 = 1000;
const MAX_OCCURRENCES: i32 = 999;
const MAX_FIELD: i32 = 32768;

const VERSION_O9A: u16 = 0x3004;
const READER_V2: i32 = 0x3006;
const WRITER_V2: i32 = 0x3009;
const VERSION_O11: i32 = 0x3008;

const GROUP_DAILY: u16 = 0x200A;
const GROUP_WEEKLY: u16 = 0x200B;
const GROUP_MONTHLY: u16 = 0x200C;
const GROUP_YEARLY: u16 = 0x200D;
const RANGE_END: i32 = 0x2021;
const RANGE_NUMBERED: i32 = 0x2022;
const RANGE_NO_END: i32 = 0x2023;

fn d(t: (i32, u32, u32)) -> NaiveDate {
    NaiveDate::from_ymd_opt(t.0, t.1, t.2).expect("constant date")
}

fn epoch() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(1601, 1, 1).expect("1601-01-01").and_hms_opt(0, 0, 0).expect("midnight")
}

fn bad(s: impl Into<String>) -> Error {
    Error::parse(s)
}

/// Minutes since 1601-01-01 of a local time.
pub fn to_rtime(t: NaiveDateTime) -> i32 {
    let m = (t - epoch()).num_seconds() as f64 / 60.0;
    // Convert.ToInt32 rounds half to even.
    let r = m.round();
    let r = if (m - m.trunc()).abs() == 0.5 && (r as i64) % 2 != 0 { r - m.signum() } else { r };
    r.clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

pub fn from_rtime(m: i32) -> Result<NaiveDateTime> {
    if !(0..=RTIME_MAX).contains(&m) {
        return Err(bad(format!("file time {m} in the recurrence is out of range")));
    }
    Ok(epoch() + Duration::minutes(i64::from(m)))
}

/// The calendar a monthly or yearly pattern counts in. Everything that is not
/// Gregorian-compatible is kept as its number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cal {
    Gregorian,
    Hijri,
    Other(u16),
}

impl Cal {
    fn from_raw(v: u16) -> Result<Cal> {
        match v {
            0..=5 | 7 | 9..=12 => Ok(Cal::Gregorian),
            6 => Ok(Cal::Hijri),
            // Hebrew, Japanese / Chinese / Korean lunar: Recurrence.GetCalendar supports them.
            8 | 14 | 15 | 20 => Ok(Cal::Other(v)),
            _ => Err(bad(format!("calendar type {v} is not supported"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pattern {
    /// Every `interval` days.
    Daily { interval: u32 },
    /// Every `interval` weeks on the days of the mask (Sunday 1 ... Saturday 64); `first_day` starts the week.
    Weekly { interval: u32, days: u8, first_day: Weekday },
    Monthly { interval: u32, day: u8, cal: Cal },
    /// `order` 1..=4 or -1 (last).
    MonthlyNth { interval: u32, days: u8, order: i8, cal: Cal },
    /// Every `interval` years.
    Yearly { interval: u32, month: u8, day: u8, cal: Cal },
    YearlyNth { interval: u32, month: u8, days: u8, order: i8, cal: Cal },
}

/// How the series ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    NoEnd,
    /// The number of occurrences (1..=999).
    Numbered(u32),
    /// The last day; `occurrences` is what the pattern generates until then (the writer stores it).
    End { occurrences: u32 },
}

/// One modified occurrence (`ExceptionInfo` plus `ExtendedException`). The `Option` fields are the properties the
/// exception changes (the `OverrideFlags` of the blob).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExceptionInfo {
    /// The occurrence this exception replaces, as the pattern generates it (date plus the series start time).
    pub original_start: NaiveDateTime,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub subject: Option<String>,
    /// `PidLidAppointmentStateFlags`.
    pub meeting_type: Option<i32>,
    pub reminder_delta: Option<i32>,
    pub reminder_set: Option<bool>,
    pub location: Option<String>,
    /// `PidLidBusyStatus` (0 free ... 4 working elsewhere).
    pub busy_status: Option<i32>,
    pub has_attachment: Option<bool>,
    pub all_day: Option<bool>,
    pub color: Option<i32>,
    /// The body differs (the flag has no data in the blob; it is in the exception's embedded message).
    pub body: bool,
    pub change_highlight: i32,
}

mod flag {
    pub const SUBJECT: u16 = 1;
    pub const MEETING_TYPE: u16 = 2;
    pub const REMINDER_DELTA: u16 = 4;
    pub const REMINDER: u16 = 8;
    pub const LOCATION: u16 = 0x10;
    pub const BUSY: u16 = 0x20;
    pub const ATTACHMENT: u16 = 0x40;
    pub const SUB_TYPE: u16 = 0x80;
    pub const COLOR: u16 = 0x100;
    pub const BODY: u16 = 0x200;
}

impl ExceptionInfo {
    fn flags(&self) -> u16 {
        let mut f = 0;
        for (on, bit) in [
            (self.subject.is_some(), flag::SUBJECT),
            (self.meeting_type.is_some(), flag::MEETING_TYPE),
            (self.reminder_delta.is_some(), flag::REMINDER_DELTA),
            (self.reminder_set.is_some(), flag::REMINDER),
            (self.location.is_some(), flag::LOCATION),
            (self.busy_status.is_some(), flag::BUSY),
            (self.has_attachment.is_some(), flag::ATTACHMENT),
            (self.all_day.is_some(), flag::SUB_TYPE),
            (self.color.is_some(), flag::COLOR),
            (self.body, flag::BODY),
        ] {
            if on {
                f |= bit;
            }
        }
        f
    }
}

/// What the reader noticed and tolerated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Anomalies {
    pub multiple_exceptions_with_same_date: bool,
    pub mismatched_original_date: bool,
    pub extra_exception_not_in_pattern: bool,
    /// An `AfterNOccur` range with 0 occurrences is read as "no end".
    pub zero_occurrences_is_no_end: bool,
}

/// A parsed (or to be written) recurrence blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub pattern: Pattern,
    /// First day of the series (the first occurrence).
    pub start_date: NaiveDate,
    pub range: Range,
    /// The range end: the end date of `Range::End`, the date of the last occurrence of `Range::Numbered`.
    pub end_date: NaiveDate,
    /// Deleted occurrences (dates; the exceptions' originals are not in here).
    pub deleted: Vec<NaiveDate>,
    /// Modified occurrences, ordered by their original date.
    pub exceptions: Vec<ExceptionInfo>,
    /// Start and end of an occurrence in minutes after midnight (the end can pass 1440).
    pub start_offset: i32,
    pub end_offset: i32,
    pub anomalies: Anomalies,
}

// ---- reading ------------------------------------------------------------------------------------------------

struct Rd<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|e| *e <= self.b.len()).ok_or_else(|| bad("the recurrence blob is incomplete"))?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().expect("2 bytes")))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }
    fn left(&self) -> usize {
        self.b.len() - self.pos
    }
    fn date(&mut self) -> Result<NaiveDateTime> {
        from_rtime(self.i32()?)
    }
    fn skip_block(&mut self) -> Result<()> {
        loop {
            let n = self.i32()?;
            if n <= 0 {
                return Ok(());
            }
            self.take(n as usize)?;
        }
    }
    // Two lengths, then the second one's number of bytes.
    fn ansi(&mut self) -> Result<String> {
        let _ = self.i16()?;
        let n = self.i16()?;
        if n < 0 {
            return Err(bad("invalid exception info substring length"));
        }
        // The code page of the item decides in Exchange; Latin-1 here (the wide string of the extended info
        // replaces it whenever the writer was Outlook 2003 or newer).
        Ok(self.take(n as usize)?.iter().map(|b| char::from(*b)).collect())
    }
    fn wide(&mut self) -> Result<String> {
        let n = i32::from(self.i16()?);
        if !(0..=MAX_FIELD).contains(&(n * 2)) {
            return Err(bad("the recurrence blob is incomplete"));
        }
        let raw = self.take(n as usize * 2)?;
        let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        Ok(String::from_utf16_lossy(&units))
    }
}

fn weekday_from_index(i: u32) -> Weekday {
    ex_pim::ALL_DAYS[(i % 7) as usize]
}

fn weekday_index(w: Weekday) -> i32 {
    w as i32
}

impl Blob {
    /// Reads a blob.
    pub fn parse(blob: &[u8]) -> Result<Blob> {
        let mut r = Rd { b: blob, pos: 0 };
        let (mut b, version, modified) = Self::parse_primary(&mut r)?;
        if r.left() > 0 {
            b.parse_exceptions(&mut r, version, modified)?;
        }
        Ok(b)
    }

    fn parse_primary(r: &mut Rd<'_>) -> Result<(Blob, i32, usize)> {
        let mut anomalies = Anomalies::default();
        let _reader_version = r.i16()?;
        let _writer_version = r.i16()?;
        let group = r.i16()? as u16;
        let kind = r.i16()?;
        let cal_raw = r.i16()? as u16;
        let mut cal = Cal::from_raw(cal_raw)?;
        let first = r.date()?;
        let period = r.i32()?;
        if group == GROUP_YEARLY && period % 12 != 0 {
            return Err(bad(format!("invalid yearly recurrence period {period}")));
        }
        let regenerating = r.i32()? != 0;
        let (mut mask, mut day, mut order) = (0i32, 0i32, 0i32);
        match kind {
            1 => mask = r.i32()?,
            2 | 10 => day = r.i32()?,
            3 | 11 => {
                mask = r.i32()?;
                order = r.i32()?;
                order = if regenerating { if order == 0 { -1 } else { order } } else if order == 5 { -1 } else { order };
            }
            4 | 12 => {
                r.i32()?;
            }
            0 => {}
            _ => return Err(bad("unknown recurrence blob type")),
        }
        let range_type = r.i32()?;
        let count = r.i32()?;
        let _first_dow = r.i32()?;
        let mut deleted: Vec<NaiveDate> = Vec::new();
        for _ in 0..r.i32()?.max(0) {
            let t = r.date()?.date();
            if !deleted.contains(&t) {
                deleted.push(t);
            }
        }
        // The modified instance dates are read for their count only: the exceptions come with their own dates.
        let mut modified: Vec<NaiveDate> = Vec::new();
        for _ in 0..r.i32()?.max(0) {
            let t = r.date()?.date();
            if modified.contains(&t) {
                anomalies.multiple_exceptions_with_same_date = true;
            } else {
                modified.push(t);
            }
        }
        let start = r.date()?.date();
        if start < d(MIN_START) {
            return Err(bad("the start date is before the minimum"));
        }
        if start > d(MAX_END) {
            return Err(bad("the start date is after the maximum"));
        }
        let end = r.date()?.date();
        let range = match range_type {
            RANGE_END => {
                if start > end {
                    return Err(bad("the end date is earlier than the start date"));
                }
                if end > d(MAX_END) {
                    return Err(bad("the end date is after the maximum"));
                }
                Range::End { occurrences: count.max(0) as u32 }
            }
            RANGE_NUMBERED => {
                if count == 0 {
                    anomalies.zero_occurrences_is_no_end = true;
                    Range::NoEnd
                } else if (1..=MAX_OCCURRENCES).contains(&count) {
                    Range::Numbered(count as u32)
                } else {
                    return Err(bad("invalid number of occurrences"));
                }
            }
            RANGE_NO_END | -1 => Range::NoEnd,
            _ => return Err(bad("unknown recurrence range type")),
        };
        let interval_of = |n: i64| -> Result<u32> {
            if n <= 0 || n > MAX_INTERVAL {
                return Err(bad(format!("invalid recurrence interval {n}")));
            }
            Ok(n as u32)
        };
        let day_mask = |m: i32| -> Result<u8> {
            if m & !0x7F != 0 || m == 0 {
                return Err(bad(format!("invalid day mask {m}")));
            }
            Ok(m as u8)
        };
        if regenerating {
            return Err(Error::unsupported("regenerating recurrence patterns (tasks) are not supported"));
        }
        let pattern = match kind {
            0 => {
                if period % 1440 != 0 || period <= 0 {
                    return Err(bad(format!("invalid minute period {period}")));
                }
                if group != GROUP_DAILY {
                    return Err(bad("invalid recurrence type and group combination"));
                }
                Pattern::Daily { interval: interval_of(i64::from(period / 1440))? }
            }
            1 => {
                let days = day_mask(mask)?;
                if group != GROUP_DAILY + 1 {
                    return Err(bad("invalid recurrence type and group combination"));
                }
                // The first day of the week is the weekday of the first date.
                Pattern::Weekly { interval: interval_of(i64::from(period))?, days, first_day: weekday_from_index(first.weekday().num_days_from_sunday()) }
            }
            2 | 10 => {
                if kind == 10 {
                    cal = Cal::Hijri;
                }
                if !(1..=31).contains(&day) {
                    return Err(bad(format!("invalid day of month {day}")));
                }
                match group {
                    GROUP_MONTHLY => Pattern::Monthly { interval: interval_of(i64::from(period))?, day: day as u8, cal },
                    GROUP_YEARLY => Pattern::Yearly { interval: interval_of(i64::from(period / 12))?, month: first.month() as u8, day: day as u8, cal },
                    _ => return Err(bad("invalid recurrence type and group combination")),
                }
            }
            3 | 11 => {
                if kind == 11 {
                    cal = Cal::Hijri;
                }
                if !((1..=4).contains(&order) || order == -1) {
                    return Err(bad(format!("invalid month occurrence {order}")));
                }
                let days = day_mask(mask)?;
                match group {
                    GROUP_MONTHLY => Pattern::MonthlyNth { interval: interval_of(i64::from(period))?, days, order: order as i8, cal },
                    GROUP_YEARLY => Pattern::YearlyNth { interval: interval_of(i64::from(period / 12))?, month: first.month() as u8, days, order: order as i8, cal },
                    _ => return Err(bad("invalid recurrence type and group combination")),
                }
            }
            _ => return Err(bad("invalid recurrence type")),
        };
        // The version block is optional; a blob that ends here is an Outlook 2003 blob.
        let mut version = VERSION_O11;
        let (mut start_offset, mut end_offset) = (0, 0);
        if r.left() >= 16 {
            let _reader2 = r.i32()?;
            version = r.i32()?;
            start_offset = r.i32()?;
            end_offset = r.i32()?;
        } else if r.left() > 0 && r.left() < 16 {
            // A truncated block: the values read before the end stay (the rest is 0).
            if r.left() >= 4 {
                let _ = r.i32()?;
            }
            if r.left() >= 4 {
                version = r.i32()?;
            }
            if r.left() >= 4 {
                start_offset = r.i32()?;
            }
            if r.left() >= 4 {
                end_offset = r.i32()?;
            }
        }
        let blob = Blob { pattern, start_date: start, range, end_date: end, deleted, exceptions: Vec::new(), start_offset, end_offset, anomalies };
        Ok((blob, version, modified.len()))
    }
}

impl Blob {
    fn parse_exceptions(&mut self, r: &mut Rd<'_>, version: i32, modified: usize) -> Result<()> {
        let n = i32::from(r.i16()?);
        if n < modified as i32 {
            return Err(bad(format!("invalid exception count {n} for {modified} modified dates")));
        }
        let mut all: Vec<(ExceptionInfo, u16)> = Vec::new();
        for _ in 0..n {
            let start = r.date()?;
            let end = r.date()?;
            let original = r.date()?;
            let flags = r.i16()? as u16;
            let mut e = ExceptionInfo { original_start: original, start, end, ..Default::default() };
            if flags & flag::SUBJECT != 0 {
                e.subject = Some(r.ansi()?);
            }
            if flags & flag::MEETING_TYPE != 0 {
                e.meeting_type = Some(r.i32()?);
            }
            if flags & flag::REMINDER_DELTA != 0 {
                e.reminder_delta = Some(r.i32()?);
            }
            if flags & flag::REMINDER != 0 {
                e.reminder_set = Some(r.i32()? != 0);
            }
            if flags & flag::LOCATION != 0 {
                e.location = Some(r.ansi()?);
            }
            if flags & flag::BUSY != 0 {
                e.busy_status = Some(r.i32()?);
            }
            if flags & flag::ATTACHMENT != 0 {
                e.has_attachment = Some(r.i32()? != 0);
            }
            if flags & flag::SUB_TYPE != 0 {
                e.all_day = Some(r.i32()? != 0);
            }
            if flags & flag::COLOR != 0 {
                e.color = Some(r.i32()?);
            }
            e.body = flags & flag::BODY != 0;
            all.push((e, flags));
        }
        if version >= VERSION_O11 {
            Self::parse_extended(r, &mut all)?;
        }
        // An exception whose original date is not in the deleted list is dropped (and noted); one that
        // is takes the date out of the deleted list.
        for (e, _) in all {
            let date = e.original_start.date();
            match self.deleted.iter().position(|x| *x == date) {
                None => self.anomalies.mismatched_original_date = true,
                Some(i) => {
                    self.deleted.remove(i);
                    match self.exceptions.iter().position(|x| x.original_start.date() == date) {
                        Some(j) => self.exceptions[j] = e,
                        None => self.exceptions.push(e),
                    }
                }
            }
        }
        self.exceptions.sort_by_key(|e| e.original_start.date());
        Ok(())
    }

    fn parse_extended(r: &mut Rd<'_>, all: &mut [(ExceptionInfo, u16)]) -> Result<()> {
        r.skip_block()?;
        for (e, flags) in all.iter_mut() {
            let n = r.i32()?;
            if n == 4 {
                e.change_highlight = r.i32()?;
                r.skip_block()?;
            } else if n > 0 {
                return Err(bad(format!("invalid number of bytes to skip {n}")));
            }
            if *flags & (flag::SUBJECT | flag::LOCATION) == 0 {
                continue;
            }
            if r.date()? != e.start {
                return Err(bad("the start time in the extended exception info differs from the exception info"));
            }
            if r.date()? != e.end {
                return Err(bad("the end time in the extended exception info differs from the exception info"));
            }
            if r.date()?.date() != e.original_start.date() {
                return Err(bad("the original time in the extended exception info differs from the exception info"));
            }
            if *flags & flag::SUBJECT != 0 {
                e.subject = Some(r.wide()?);
            }
            if *flags & flag::LOCATION != 0 {
                e.location = Some(r.wide()?);
            }
            r.skip_block()?;
        }
        r.skip_block()
    }

    fn first_instance_since_1601(&self) -> NaiveDateTime {
        let base = epoch().date();
        let days = (self.start_date - base).num_days();
        let first_of_month = |y: i32, m: u32| NaiveDate::from_ymd_opt(y, m, 1).expect("valid month").and_hms_opt(0, 0, 0).expect("midnight");
        let at = |n: i64| epoch() + Duration::days(n);
        match &self.pattern {
            Pattern::Daily { interval } => at(days % i64::from(*interval)),
            Pattern::Weekly { interval, first_day, .. } => {
                let dow = i64::from(self.start_date.weekday().num_days_from_sunday());
                let val = i64::from(weekday_index(*first_day));
                let off = if dow >= val { val - dow } else { val - (7 + dow) };
                at((off + days) % (i64::from(*interval) * 7))
            }
            Pattern::Monthly { interval, .. } | Pattern::MonthlyNth { interval, .. } => {
                let months = i64::from(self.start_date.year() - 1601) * 12 + i64::from(self.start_date.month()) - 1;
                let m = months % i64::from(*interval);
                first_of_month(1601 + (m / 12) as i32, (m % 12) as u32 + 1)
            }
            Pattern::Yearly { month, .. } | Pattern::YearlyNth { month, .. } => first_of_month(1601, u32::from(*month)),
        }
    }

    /// Writes the blob.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut w: Vec<u8> = Vec::with_capacity(256);
        self.write_primary(&mut w);
        self.write_exceptions(&mut w);
        self.write_extended(&mut w);
        w
    }

    /// The primary blob alone, as a task stores it (`ToByteArray(generatePrimaryBlobOnly: true)`), for a regenerating
    /// pattern when `regenerating` (`RegeneratingPattern`: tasks only).
    pub fn primary_bytes(&self, regenerating: bool) -> Vec<u8> {
        let mut w: Vec<u8> = Vec::with_capacity(128);
        self.write_primary_as(&mut w, regenerating);
        w
    }

    fn write_primary(&self, w: &mut Vec<u8>) {
        self.write_primary_as(w, false);
    }

    fn write_primary_as(&self, w: &mut Vec<u8>, regen: bool) {
        let (group, kind, period, mask, day, order, cal) = match &self.pattern {
            Pattern::Weekly { interval, .. } if regen => (GROUP_WEEKLY, 0i16, interval * 7 * 1440, 0, 0, 0, Cal::Gregorian),
            Pattern::Monthly { interval, .. } if regen => (GROUP_MONTHLY, 2, *interval, 0, 1, 0, Cal::Gregorian),
            Pattern::Yearly { interval, .. } if regen => (GROUP_YEARLY, 2, interval * 12, 0, 1, 0, Cal::Gregorian),
            Pattern::Daily { interval } => (GROUP_DAILY, 0i16, interval * 1440, 0, 0, 0, Cal::Gregorian),
            Pattern::Weekly { interval, days, .. } => (GROUP_WEEKLY, 1, *interval, i32::from(*days), 0, 0, Cal::Gregorian),
            Pattern::Monthly { interval, day, cal } => (GROUP_MONTHLY, if *cal == Cal::Hijri { 10 } else { 2 }, *interval, 0, i32::from(*day), 0, *cal),
            Pattern::Yearly { interval, day, cal, .. } => (GROUP_YEARLY, if *cal == Cal::Hijri { 10 } else { 2 }, interval * 12, 0, i32::from(*day), 0, *cal),
            Pattern::MonthlyNth { interval, days, order, cal } => (GROUP_MONTHLY, if *cal == Cal::Hijri { 11 } else { 3 }, *interval, i32::from(*days), 0, i32::from(*order), *cal),
            Pattern::YearlyNth { interval, days, order, cal, .. } => (GROUP_YEARLY, if *cal == Cal::Hijri { 11 } else { 3 }, interval * 12, i32::from(*days), 0, i32::from(*order), *cal),
        };
        w.extend(VERSION_O9A.to_le_bytes());
        w.extend(VERSION_O9A.to_le_bytes());
        w.extend(group.to_le_bytes());
        w.extend(kind.to_le_bytes());
        let cal_raw: i16 = match cal {
            Cal::Gregorian | Cal::Hijri => 0,
            Cal::Other(v) => v as i16,
        };
        w.extend(cal_raw.to_le_bytes());
        put_i32(w, to_rtime(self.first_instance_since_1601()));
        put_i32(w, period as i32);
        put_i32(w, i32::from(regen));
        match kind {
            1 => put_i32(w, mask),
            2 | 10 => put_i32(w, day),
            3 | 11 => {
                put_i32(w, mask);
                put_i32(w, if order == -1 { 5 } else { order });
            }
            _ => {}
        }
        let (range_type, count) = match self.range {
            Range::End { occurrences } => (RANGE_END, occurrences as i32),
            Range::Numbered(n) => (RANGE_NUMBERED, n as i32),
            Range::NoEnd => (RANGE_NO_END, 10),
        };
        put_i32(w, range_type);
        put_i32(w, count);
        put_i32(w, if let (Pattern::Weekly { first_day, .. }, false) = (&self.pattern, regen) { weekday_index(*first_day) } else { 0 });
        let mut dates: Vec<NaiveDate> = self.deleted.clone();
        dates.extend(self.exceptions.iter().map(|e| e.original_start.date()));
        dates.sort();
        put_i32(w, dates.len() as i32);
        for t in &dates {
            put_i32(w, to_rtime(t.and_hms_opt(0, 0, 0).expect("midnight")));
        }
        put_i32(w, self.exceptions.len() as i32);
        for e in &self.exceptions {
            put_i32(w, to_rtime(e.start.date().and_hms_opt(0, 0, 0).expect("midnight")));
        }
        put_i32(w, to_rtime(self.start_date.and_hms_opt(0, 0, 0).expect("midnight")));
        put_i32(w, if self.range == Range::NoEnd { NO_END_RTIME } else { to_rtime(self.end_date.and_hms_opt(0, 0, 0).expect("midnight")) });
        put_i32(w, READER_V2);
        put_i32(w, WRITER_V2);
        put_i32(w, self.start_offset);
        put_i32(w, self.end_offset);
    }

    fn write_exceptions(&self, w: &mut Vec<u8>) {
        w.extend((self.exceptions.len() as i16).to_le_bytes());
        for e in &self.exceptions {
            put_i32(w, to_rtime(e.start));
            put_i32(w, to_rtime(e.end));
            put_i32(w, to_rtime(e.original_start));
            w.extend((e.flags() as i16).to_le_bytes());
            if let Some(s) = &e.subject {
                put_ansi(w, s);
            }
            if let Some(v) = e.meeting_type {
                put_i32(w, v);
            }
            if let Some(v) = e.reminder_delta {
                put_i32(w, v);
            }
            if let Some(v) = e.reminder_set {
                put_i32(w, i32::from(v));
            }
            if let Some(s) = &e.location {
                put_ansi(w, s);
            }
            if let Some(v) = e.busy_status {
                put_i32(w, v);
            }
            if let Some(v) = e.has_attachment {
                put_i32(w, i32::from(v));
            }
            if let Some(v) = e.all_day {
                put_i32(w, i32::from(v));
            }
            if let Some(v) = e.color {
                put_i32(w, v);
            }
        }
    }

    fn write_extended(&self, w: &mut Vec<u8>) {
        put_i32(w, 0);
        for e in &self.exceptions {
            put_i32(w, 4);
            put_i32(w, e.change_highlight);
            put_i32(w, 0);
            if e.subject.is_some() || e.location.is_some() {
                put_i32(w, to_rtime(e.start));
                put_i32(w, to_rtime(e.end));
                put_i32(w, to_rtime(e.original_start));
                for s in [&e.subject, &e.location].into_iter().flatten() {
                    let units: Vec<u16> = s.encode_utf16().collect();
                    w.extend((units.len() as i16).to_le_bytes());
                    for u in units {
                        w.extend(u.to_le_bytes());
                    }
                }
                put_i32(w, 0);
            }
        }
        put_i32(w, 0);
    }
}

fn put_i32(w: &mut Vec<u8>, v: i32) {
    w.extend(v.to_le_bytes());
}

fn put_ansi(w: &mut Vec<u8>, s: &str) {
    let bytes: Vec<u8> = s.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect();
    w.extend(((bytes.len() + 1) as i16).to_le_bytes());
    w.extend((bytes.len() as i16).to_le_bytes());
    w.extend(bytes);
}

// ---- the model ----------------------------------------------------------------------------------------------

/// Iterates the local start times a rule generates, honouring an instant `UNTIL` in `zone`.
fn occurrences<'a>(rule: &'a crate::recur::RRule, start: NaiveDateTime, zone: &'a Zone) -> impl Iterator<Item = NaiveDateTime> + 'a {
    let until = match rule.until {
        Some(Until::Utc(t)) => Some(t),
        _ => None,
    };
    rule.iter_local(start, None).take(200_000).take_while(move |l| until.is_none_or(|u| zone.local_to_utc(*l) <= u))
}

fn local_date(zone: &Zone, all_day: bool, t: DateTime<Utc>) -> NaiveDate {
    if all_day { all_day_date(zone, t) } else { zone.to_local(t).date() }
}

fn midnight(d: NaiveDate) -> NaiveDateTime {
    d.and_hms_opt(0, 0, 0).expect("midnight")
}

fn mask_of(days: &[Weekday]) -> u8 {
    Weekday::mask(days) as u8
}

impl Blob {
    /// The blob of a recurring calendar item, with its times in `zone` (the series time zone).
    pub fn from_item(c: &CalendarItem, zone: &Zone) -> Result<Blob> {
        let rec = c.recurrence.as_ref().ok_or_else(|| Error::invalid("item is not recurring"))?;
        let start = c.start.ok_or_else(|| Error::invalid("recurring item without a start"))?;
        let end = c.end.unwrap_or(start);
        let (start_local, end_local) = if c.all_day {
            let (sd, ed) = (all_day_date(zone, start), all_day_date(zone, end));
            let ed = if ed > sd { ed } else { sd + Duration::days(1) };
            (midnight(sd), midnight(ed))
        } else {
            (zone.to_local(start), zone.to_local(end).max(zone.to_local(start)))
        };
        let rule = rule_from_pim(rec);
        let first = occurrences(&rule, start_local, zone).next().ok_or_else(|| Error::invalid("the recurrence has no occurrence"))?;
        let start_date = first.date();
        let start_offset = (start_local - midnight(start_local.date())).num_minutes() as i32;
        let end_offset = start_offset + (end_local - start_local).num_minutes() as i32;
        let cal = Cal::Gregorian;
        let mask_days = |days: &[Weekday]| mask_of(days);
        let interval = rec.interval.max(1);
        let pattern = match &rec.pattern {
            RecurrencePattern::Daily => Pattern::Daily { interval },
            RecurrencePattern::Weekly { days } => Pattern::Weekly { interval, days: mask_days(days), first_day: rec.first_day_of_week.unwrap_or(Weekday::Sunday) },
            RecurrencePattern::MonthlyByDate { day } => Pattern::Monthly { interval, day: *day, cal },
            RecurrencePattern::MonthlyByWeekday { week, days } => Pattern::MonthlyNth { interval, days: mask_days(days), order: order_of(*week), cal },
            RecurrencePattern::YearlyByDate { month, day } => Pattern::Yearly { interval, month: *month, day: *day, cal },
            RecurrencePattern::YearlyByWeekday { month, week, days } => Pattern::YearlyNth { interval, month: *month, days: mask_days(days), order: order_of(*week), cal },
        };
        let (range, end_date) = match &rec.range {
            RecurrenceRange::NoEnd => (Range::NoEnd, start_date),
            RecurrenceRange::Count { occurrences: n } => {
                let n = (*n).clamp(1, MAX_OCCURRENCES as u32);
                let last = occurrences(&rule, start_local, zone).nth(n as usize - 1).map_or(start_date, |l| l.date());
                (Range::Numbered(n), last)
            }
            RecurrenceRange::Until { .. } => {
                let until = match rule.until {
                    Some(Until::Date(x)) => x,
                    Some(Until::Local(l)) => l.date(),
                    Some(Until::Utc(t)) => zone.to_local(t).date(),
                    None => start_date,
                };
                let n = occurrences(&rule, start_local, zone).take_while(|l| l.date() <= until).count();
                (Range::End { occurrences: n as u32 }, until)
            }
        };
        let at_start = |date: NaiveDate| midnight(date) + Duration::minutes(i64::from(start_offset));
        let mut exceptions: Vec<ExceptionInfo> = Vec::new();
        for e in &c.exceptions {
            let Some(orig) = e.original_start else { continue };
            let od = local_date(zone, c.all_day, orig);
            if exceptions.iter().any(|x| x.original_start.date() == od) {
                continue;
            }
            let duration = end_local - start_local;
            let to_local = |t: DateTime<Utc>| if e.all_day { midnight(all_day_date(zone, t)) } else { zone.to_local(t) };
            let (es, ee) = match (e.start, e.end) {
                (Some(a), Some(b)) => (to_local(a), to_local(b).max(to_local(a))),
                (Some(a), None) => (to_local(a), to_local(a) + duration),
                (None, _) => (at_start(od), at_start(od) + duration),
            };
            exceptions.push(exception_from_model(c, e, at_start(od), es, ee));
        }
        exceptions.sort_by_key(|e| e.original_start.date());
        let mut deleted: Vec<NaiveDate> = c.deleted_occurrences.iter().map(|t| local_date(zone, c.all_day, *t)).filter(|d| !exceptions.iter().any(|e| e.original_start.date() == *d)).collect();
        deleted.sort();
        deleted.dedup();
        Ok(Blob { pattern, start_date, range, end_date, deleted, exceptions, start_offset, end_offset, anomalies: Anomalies::default() })
    }

    /// The model recurrence of the pattern and range.
    pub fn to_recurrence(&self) -> Result<Recurrence> {
        let days_of = |m: u8| Weekday::from_mask(u32::from(m));
        let unsupported = |cal: &Cal| (*cal != Cal::Gregorian).then(|| Error::unsupported("recurrence in a calendar other than the Gregorian one"));
        let (pattern, interval, first_day_of_week) = match &self.pattern {
            Pattern::Daily { interval } => (RecurrencePattern::Daily, *interval, None),
            Pattern::Weekly { interval, days, first_day } => (RecurrencePattern::Weekly { days: days_of(*days) }, *interval, Some(*first_day)),
            Pattern::Monthly { interval, day, cal } => {
                if let Some(e) = unsupported(cal) {
                    return Err(e);
                }
                (RecurrencePattern::MonthlyByDate { day: *day }, *interval, None)
            }
            Pattern::MonthlyNth { interval, days, order, cal } => {
                if let Some(e) = unsupported(cal) {
                    return Err(e);
                }
                (RecurrencePattern::MonthlyByWeekday { week: week_of(*order), days: days_of(*days) }, *interval, None)
            }
            Pattern::Yearly { interval, month, day, cal } => {
                if let Some(e) = unsupported(cal) {
                    return Err(e);
                }
                (RecurrencePattern::YearlyByDate { month: *month, day: *day }, *interval, None)
            }
            Pattern::YearlyNth { interval, month, days, order, cal } => {
                if let Some(e) = unsupported(cal) {
                    return Err(e);
                }
                (RecurrencePattern::YearlyByWeekday { month: *month, week: week_of(*order), days: days_of(*days) }, *interval, None)
            }
        };
        let range = match self.range {
            Range::NoEnd => RecurrenceRange::NoEnd,
            Range::Numbered(n) => RecurrenceRange::Count { occurrences: n },
            Range::End { .. } => RecurrenceRange::Until { date: chrono::TimeZone::from_utc_datetime(&Utc, &midnight(self.end_date)) },
        };
        Ok(Recurrence { pattern, interval, range, first_day_of_week })
    }

    /// Stores the recurrence in the item: pattern, range, deleted and modified occurrences. The item's start and
    /// end are kept when it has them (Outlook saves them as separate properties), else the first occurrence is
    /// used. Exceptions the pattern does not generate are dropped, as Exchange does
    /// (`AnomaliesFlags.ExtraExceptionNotInPattern`). Errors with [`Error::Unsupported`] for patterns the model
    /// cannot hold; the item is then unchanged.
    pub fn apply_to_item(&self, c: &mut CalendarItem, zone: &Zone) -> Result<()> {
        let rec = self.to_recurrence()?;
        let at = |date: NaiveDate, minutes: i32| zone.local_to_utc(midnight(date) + Duration::minutes(i64::from(minutes)));
        let local_start = midnight(self.start_date) + Duration::minutes(i64::from(self.start_offset));
        let rule = rule_from_pim(&rec);
        let generated: Vec<NaiveDate> = {
            let last = self.exceptions.iter().map(|e| e.original_start.date()).chain(self.deleted.iter().copied()).max();
            occurrences(&rule, local_start, zone).take_while(|l| last.is_some_and(|m| l.date() <= m)).map(|l| l.date()).collect()
        };
        let master_start = c.start.unwrap_or_else(|| at(self.start_date, self.start_offset));
        let master_end = c.end.unwrap_or_else(|| at(self.start_date, self.end_offset));
        let mut exceptions: Vec<CalendarException> = Vec::new();
        for e in &self.exceptions {
            if !generated.contains(&e.original_start.date()) {
                continue;
            }
            // What the blob does not carry (body, attendees, categories, sensitivity) stays with the exception already stored.
            let old = c.exceptions.iter().find(|o| o.original_start.is_some_and(|t| local_date(zone, c.all_day, t) == e.original_start.date()));
            exceptions.push(exception_to_model(c, e, zone, old));
        }
        let deleted: Vec<DateTime<Utc>> = self.deleted.iter().map(|d| at(*d, self.start_offset)).collect();
        c.start = Some(master_start);
        c.end = Some(master_end);
        c.recurrence = Some(rec);
        c.exceptions = exceptions;
        c.deleted_occurrences = deleted;
        Ok(())
    }

    /// The numbers `PidLidRecurrenceType`, `PidLidStartRecurrenceDate` / `Time` derive from the blob.
    pub fn derived(&self) -> Derived {
        let recurrence_type = match self.pattern {
            Pattern::Daily { .. } => 1,
            Pattern::Weekly { .. } => 2,
            Pattern::Monthly { .. } | Pattern::MonthlyNth { .. } => 3,
            Pattern::Yearly { .. } | Pattern::YearlyNth { .. } => 4,
        };
        let o = self.start_offset.max(0) as u32;
        let (h, m) = (o / 60 % 24, o % 60);
        Derived {
            recurrence_type,
            clip_start: midnight(self.start_date),
            clip_end: if self.range == Range::NoEnd { midnight(d(MAX_END)) } else { midnight(self.end_date) },
            start_recur_date: ((self.start_date.year() << 9) + ((self.start_date.month() as i32) << 5) + self.start_date.day() as i32),
            start_recur_time: ((h << 12) + (m << 6)) as i32,
        }
    }
}


/// The display name of a Windows time zone (`PidLidTimeZoneDescription`), en-US.
pub fn zone_display_name(windows_name: &str) -> Option<&'static str> {
    if windows_name == "UTC" {
        return Some("(UTC) Coordinated Universal Time");
    }
    zone_names::DISPLAY_NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(windows_name)).map(|(_, d)| *d)
}

/// The values of every property Exchange keeps for a recurring appointment, as an Outlook client reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapiProps {
    /// `PidLidAppointmentRecur`.
    pub blob: Vec<u8>,
    /// `PidLidRecurrenceType`.
    pub recurrence_type: i32,
    /// `PidLidRecurrencePattern`.
    pub pattern_text: String,
    /// `PidLidClipStart` / `PidLidClipEnd`: local midnight of the first day and the end date, as UTC.
    pub clip_start: DateTime<Utc>,
    pub clip_end: DateTime<Utc>,
    /// `PidLidTimeZoneStruct` (48 bytes), `PidLidTimeZoneDescription`, `PidLidAppointmentTimeZoneDefinitionRecur`
    /// (also the start and end display definitions).
    pub tz_struct: [u8; 48],
    pub tz_description: String,
    pub tz_definition: Vec<u8>,
    /// `PidLidStartRecurrenceDate` / `PidLidStartRecurrenceTime`.
    pub start_recur_date: i32,
    pub start_recur_time: i32,
    /// First occurrence: `PidLidAppointmentStartWhole` / `EndWhole` (the series' start moves to its first occurrence).
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl MapiProps {
    /// The properties of a recurring item at `now` (the pattern text counts the occurrences still to come).
    pub fn of(c: &CalendarItem, now: DateTime<Utc>) -> Result<MapiProps> {
        let zone = Zone::for_item(c);
        let blob = Blob::from_item(c, &zone)?;
        let derived = blob.derived();
        let rules = zone.to_rules(blob.start_date.year());
        let windows = zone.windows_name().unwrap_or_else(|| zone.name());
        let at = |date: NaiveDate, minutes: i32| zone.local_to_utc(midnight(date) + Duration::minutes(i64::from(minutes)));
        Ok(MapiProps {
            blob: blob.to_bytes(),
            recurrence_type: derived.recurrence_type,
            pattern_text: blob.when(zone.to_local(now)),
            clip_start: zone.local_to_utc(derived.clip_start),
            clip_end: zone.local_to_utc(derived.clip_end),
            tz_struct: crate::tz::wire::to_timezone_struct(&rules),
            tz_description: zone_display_name(&windows).map_or(windows.clone(), str::to_owned),
            tz_definition: crate::tz::wire::to_tz_definition(&rules),
            start_recur_date: derived.start_recur_date,
            start_recur_time: derived.start_recur_time,
            start: at(blob.start_date, blob.start_offset),
            end: at(blob.start_date, blob.end_offset),
        })
    }
}

/// Values of the properties Exchange derives from the recurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derived {
    /// `PidLidRecurrenceType`: 1 daily, 2 weekly, 3 monthly, 4 yearly.
    pub recurrence_type: i32,
    /// `PidLidClipStart` / `PidLidClipEnd` (local wall clock midnight).
    pub clip_start: NaiveDateTime,
    pub clip_end: NaiveDateTime,
    pub start_recur_date: i32,
    pub start_recur_time: i32,
}

fn order_of(week: u8) -> i8 {
    if week >= 5 { -1 } else { week.max(1) as i8 }
}

fn week_of(order: i8) -> u8 {
    if order == -1 { 5 } else { order as u8 }
}

// What an exception changes compared with the master: the properties Exchange has in the exception's bag.
fn exception_from_model(c: &CalendarItem, e: &CalendarException, original: NaiveDateTime, start: NaiveDateTime, end: NaiveDateTime) -> ExceptionInfo {
    let mut x = ExceptionInfo { original_start: original, start, end, ..Default::default() };
    if !e.subject.is_empty() && e.subject != c.subject {
        x.subject = Some(e.subject.clone());
    }
    if !e.location.is_empty() && e.location != c.location {
        x.location = Some(e.location.clone());
    }
    if e.busy != c.busy {
        x.busy_status = Some(e.busy.eas() as i32);
    }
    if e.reminder_minutes != c.reminder_minutes {
        x.reminder_set = Some(e.reminder_minutes.is_some());
        x.reminder_delta = e.reminder_minutes.map(|m| m.min(i32::MAX as u32) as i32);
    }
    if e.all_day != c.all_day {
        x.all_day = Some(e.all_day);
    }
    if e.body.as_ref().is_some_and(|b| Some(b) != c.body.as_ref()) {
        x.body = true;
    }
    x
}

fn exception_to_model(c: &CalendarItem, x: &ExceptionInfo, zone: &Zone, old: Option<&CalendarException>) -> CalendarException {
    let all_day = x.all_day.unwrap_or(c.all_day);
    let reminder_minutes = match (x.reminder_set, x.reminder_delta) {
        (Some(false), _) => None,
        (Some(true), Some(d)) | (None, Some(d)) => Some(d.max(0) as u32),
        (Some(true), None) => c.reminder_minutes.or(Some(15)),
        (None, None) => c.reminder_minutes,
    };
    CalendarException {
        original_start: Some(zone.local_to_utc(x.original_start)),
        start: Some(zone.local_to_utc(x.start)),
        end: Some(zone.local_to_utc(x.end)),
        all_day,
        subject: x.subject.clone().unwrap_or_else(|| c.subject.clone()),
        location: x.location.clone().unwrap_or_else(|| c.location.clone()),
        // The blob only says that the body differs; it is in the exception's embedded message.
        body: if x.body { old.and_then(|o| o.body.clone()).or_else(|| c.body.clone()) } else { c.body.clone() },
        busy: x.busy_status.map_or(c.busy, |b| BusyStatus::from_eas(i64::from(b))),
        sensitivity: old.map_or(c.sensitivity, |o| o.sensitivity),
        reminder_minutes,
        categories: old.map_or_else(|| c.categories.clone(), |o| o.categories.clone()),
        attendees: old.map(|o| o.attendees.clone()).unwrap_or_default(),
        // The exception's own attachments (in the embedded message) an earlier read kept; the recurrence blob does
        // not carry them.
        attachments: old.map(|o| o.attachments.clone()).unwrap_or_default(),
        reply_time: old.and_then(|o| o.reply_time),
        created: old.and_then(|o| o.created),
        modified: old.and_then(|o| o.modified),
        extra: old.map(|o| o.extra.clone()).unwrap_or_default(),
    }
}

mod when;
mod zone_names;

#[cfg(test)]
mod lab_vectors;
#[cfg(test)]
mod tests;
