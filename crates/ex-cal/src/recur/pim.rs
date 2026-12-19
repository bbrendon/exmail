//! Mapping between [`RRule`] and the protocol-neutral [`ex_pim::Recurrence`].

use super::rule::{ByDay, Freq, RRule, Until, weekday_of};
use crate::error::{Error, Result};
use crate::tz::Zone;
use chrono::{DateTime, NaiveDateTime, TimeZone as _, Timelike, Utc};
use ex_pim::{Recurrence, RecurrencePattern, RecurrenceRange, Weekday};

/// `ex-pim` `Until` to the rule's form: a date-only value (midnight or 23:59:59 UTC) is a calendar date.
fn until_from_pim(t: DateTime<Utc>) -> Until {
    let n = t.naive_utc();
    let (h, m, s) = (n.hour(), n.minute(), n.second());
    if (h, m, s) == (0, 0, 0) || (h, m, s) == (23, 59, 59) { Until::Date(n.date()) } else { Until::Utc(t) }
}

fn until_to_pim(u: Until, zone: &Zone) -> DateTime<Utc> {
    match u {
        Until::Date(d) => Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0).unwrap()),
        Until::Local(l) => zone.local_to_utc(l),
        Until::Utc(t) => t,
    }
}

/// The storage limits of a recurrence. `start` is the first occurrence.
// IntervalRecurrencePattern.RecurrenceInterval and NumberedRecurrenceRange.IsValidNumberedRecurrenceRange throw
// for values outside of them. Callers that import a recurrence from outside (iCalendar, EWS, EAS) reject it.
pub fn check_limits(r: &Recurrence, start: DateTime<Utc>) -> Result<()> {
    use chrono::Datelike;
    if r.interval < 1 || r.interval > 1000 {
        return Err(Error::invalid(format!("recurrence interval {} outside 1..=1000", r.interval)));
    }
    if start.date_naive() < chrono::NaiveDate::from_ymd_opt(1601, 4, 1).unwrap() {
        return Err(Error::invalid("recurrence starts before 1601-04-01"));
    }
    match &r.range {
        RecurrenceRange::Count { occurrences } if *occurrences < 1 || *occurrences > 999 => Err(Error::invalid(format!("{occurrences} occurrences outside 1..=999"))),
        RecurrenceRange::Until { date } if date.date_naive() >= chrono::NaiveDate::from_ymd_opt(4500, 9, 1).unwrap() => Err(Error::invalid(format!("recurrence ends in {}, after 4500-09-01", date.year()))),
        _ => Ok(()),
    }
}

/// Builds the rule for a pim recurrence. Exchange semantics apply (`clamp`): the 31st of a month falls on the
/// last day of shorter months.
pub fn rule_from_pim(r: &Recurrence) -> RRule {
    let mut rule = match &r.pattern {
        RecurrencePattern::Daily => RRule::new(Freq::Daily),
        RecurrencePattern::Weekly { days } => {
            let mut x = RRule::new(Freq::Weekly);
            x.by_day = days.iter().map(|d| ByDay { nth: 0, weekday: *d }).collect();
            x
        }
        RecurrencePattern::MonthlyByDate { day } => {
            let mut x = RRule::new(Freq::Monthly);
            x.by_month_day = vec![i8::try_from(*day).unwrap_or(31).clamp(1, 31)];
            x
        }
        RecurrencePattern::MonthlyByWeekday { week, days } => {
            let mut x = RRule::new(Freq::Monthly);
            set_weekday_part(&mut x, *week, days);
            x
        }
        RecurrencePattern::YearlyByDate { month, day } => {
            let mut x = RRule::new(Freq::Yearly);
            x.by_month = vec![(*month).clamp(1, 12)];
            x.by_month_day = vec![i8::try_from(*day).unwrap_or(31).clamp(1, 31)];
            x
        }
        RecurrencePattern::YearlyByWeekday { month, week, days } => {
            let mut x = RRule::new(Freq::Yearly);
            x.by_month = vec![(*month).clamp(1, 12)];
            set_weekday_part(&mut x, *week, days);
            x
        }
    };
    rule.interval = r.interval.max(1);
    rule.wkst = r.first_day_of_week.unwrap_or(Weekday::Sunday);
    rule.clamp = true;
    match r.range {
        ex_pim::RecurrenceRange::NoEnd => {}
        ex_pim::RecurrenceRange::Count { occurrences } => rule.count = Some(occurrences),
        ex_pim::RecurrenceRange::Until { date } => rule.until = Some(until_from_pim(date)),
    }
    rule
}

fn set_weekday_part(x: &mut RRule, week: u8, days: &[Weekday]) {
    let nth: i8 = if week >= 5 { -1 } else { week.max(1) as i8 };
    if days.len() == 1 {
        x.by_day = vec![ByDay { nth, weekday: days[0] }];
    } else {
        x.by_day = days.iter().map(|d| ByDay { nth: 0, weekday: *d }).collect();
        x.by_set_pos = vec![i16::from(nth)];
    }
}

/// Converts a rule to the pim form. `start_local` supplies the defaults (weekday, day of month, month).
/// Rules the model cannot express (several months, several month days, `BYSETPOS` combinations that are not
/// "n-th weekday", `UNTIL` and `COUNT` together, ...) give [`Error::Unsupported`].
pub fn rule_to_pim(rule: &RRule, start_local: NaiveDateTime, zone: &Zone) -> Result<Recurrence> {
    let start = start_local.date();
    let unsupported = |what: &str| Error::unsupported(format!("recurrence {what}"));
    let nth_of = |b: &ByDay| -> Result<u8> {
        match b.nth {
            -1 => Ok(5),
            n @ 1..=4 => Ok(n as u8),
            _ => Err(unsupported("n-th weekday outside first..fourth and last")),
        }
    };
    // Weekday part of a monthly / yearly pattern: (week, days).
    let weekday_part = |rule: &RRule| -> Result<(u8, Vec<Weekday>)> {
        if rule.by_day.len() == 1 && rule.by_day[0].nth != 0 {
            if !rule.by_set_pos.is_empty() {
                return Err(unsupported("BYSETPOS with a numbered BYDAY"));
            }
            return Ok((nth_of(&rule.by_day[0])?, vec![rule.by_day[0].weekday]));
        }
        if rule.by_day.iter().any(|b| b.nth != 0) {
            return Err(unsupported("mixed numbered BYDAY"));
        }
        let days: Vec<Weekday> = rule.by_day.iter().map(|b| b.weekday).collect();
        match rule.by_set_pos.as_slice() {
            [p] if *p == -1 => Ok((5, days)),
            [p] if (1..=4).contains(p) => Ok((*p as u8, days)),
            _ => Err(unsupported("BYDAY set without a single BYSETPOS")),
        }
    };
    let pattern = match rule.freq {
        Freq::Daily => {
            if !rule.by_day.is_empty() || !rule.by_month_day.is_empty() || !rule.by_month.is_empty() {
                return Err(unsupported("DAILY with BYxxx parts"));
            }
            RecurrencePattern::Daily
        }
        Freq::Weekly => {
            if !rule.by_month_day.is_empty() || !rule.by_month.is_empty() || !rule.by_set_pos.is_empty() {
                return Err(unsupported("WEEKLY with BYxxx parts"));
            }
            let mut days: Vec<Weekday> = rule.by_day.iter().map(|b| b.weekday).collect();
            if days.is_empty() {
                days.push(weekday_of(start));
            }
            days.sort();
            days.dedup();
            RecurrencePattern::Weekly { days }
        }
        Freq::Monthly => {
            if !rule.by_month.is_empty() {
                return Err(unsupported("MONTHLY with BYMONTH"));
            }
            if !rule.by_day.is_empty() {
                if !rule.by_month_day.is_empty() {
                    return Err(unsupported("BYDAY with BYMONTHDAY"));
                }
                let (week, days) = weekday_part(rule)?;
                RecurrencePattern::MonthlyByWeekday { week, days }
            } else {
                RecurrencePattern::MonthlyByDate { day: month_day_of(rule, start.format("%d").to_string().parse().unwrap_or(1))? }
            }
        }
        Freq::Yearly => {
            let month = match rule.by_month.as_slice() {
                [] => start.format("%m").to_string().parse().unwrap_or(1),
                [m] => *m,
                _ => return Err(unsupported("YEARLY with several months")),
            };
            if !rule.by_day.is_empty() {
                if !rule.by_month_day.is_empty() || rule.by_month.is_empty() {
                    return Err(unsupported("YEARLY BYDAY without a single month"));
                }
                let (week, days) = weekday_part(rule)?;
                RecurrencePattern::YearlyByWeekday { month, week, days }
            } else {
                RecurrencePattern::YearlyByDate { month, day: month_day_of(rule, start.format("%d").to_string().parse().unwrap_or(1))? }
            }
        }
    };
    let range = match (rule.count, rule.until) {
        (Some(c), _) => RecurrenceRange::Count { occurrences: c },
        (None, Some(u)) => RecurrenceRange::Until { date: until_to_pim(u, zone) },
        (None, None) => RecurrenceRange::NoEnd,
    };
    Ok(Recurrence { pattern, interval: rule.interval.max(1), range, first_day_of_week: (rule.freq == Freq::Weekly).then_some(rule.wkst) })
}

fn month_day_of(rule: &RRule, default: u8) -> Result<u8> {
    match rule.by_month_day.as_slice() {
        [] => Ok(default),
        [d] if *d > 0 => Ok(*d as u8),
        // Exchange's "last day" is day 31 with clamping.
        [d] if *d == -1 => Ok(31),
        _ => Err(Error::unsupported("recurrence BYMONTHDAY list")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn start() -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, 4).unwrap().and_hms_opt(9, 0, 0).unwrap()
    }

    #[test]
    fn storage_limits() {
        let t = |y, m, d| Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap();
        let mut r = Recurrence { pattern: RecurrencePattern::Daily, interval: 1000, range: RecurrenceRange::Count { occurrences: 999 }, first_day_of_week: None };
        assert!(check_limits(&r, t(2026, 12, 4)).is_ok());
        r.interval = 1001;
        assert!(check_limits(&r, t(2026, 12, 4)).is_err());
        r.interval = 0;
        assert!(check_limits(&r, t(2026, 12, 4)).is_err());
        r.interval = 1;
        r.range = RecurrenceRange::Count { occurrences: 1000 };
        assert!(check_limits(&r, t(2026, 12, 4)).is_err());
        r.range = RecurrenceRange::Until { date: t(4500, 9, 1) };
        assert!(check_limits(&r, t(2026, 12, 4)).is_err());
        r.range = RecurrenceRange::Until { date: t(4500, 8, 31) };
        assert!(check_limits(&r, t(2026, 12, 4)).is_ok());
        assert!(check_limits(&r, t(1601, 3, 31)).is_err());
    }

    fn rt(r: Recurrence) {
        let zone = Zone::utc();
        let rule = rule_from_pim(&r);
        let back = rule_to_pim(&rule, start(), &zone).unwrap();
        assert_eq!(back.pattern, r.pattern);
        assert_eq!(back.interval, r.interval);
        assert_eq!(back.range, r.range);
    }

    #[test]
    fn pim_round_trips() {
        let range = RecurrenceRange::Count { occurrences: 7 };
        rt(Recurrence { pattern: RecurrencePattern::Daily, interval: 2, range: range.clone(), first_day_of_week: None });
        rt(Recurrence { pattern: RecurrencePattern::Weekly { days: vec![Weekday::Monday, Weekday::Friday] }, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: Some(Weekday::Monday) });
        rt(Recurrence { pattern: RecurrencePattern::MonthlyByDate { day: 15 }, interval: 1, range: range.clone(), first_day_of_week: None });
        rt(Recurrence { pattern: RecurrencePattern::MonthlyByDate { day: 31 }, interval: 1, range: range.clone(), first_day_of_week: None });
        rt(Recurrence { pattern: RecurrencePattern::MonthlyByWeekday { week: 5, days: vec![Weekday::Friday] }, interval: 1, range: range.clone(), first_day_of_week: None });
        rt(Recurrence { pattern: RecurrencePattern::MonthlyByWeekday { week: 4, days: vec![Weekday::Thursday] }, interval: 3, range: range.clone(), first_day_of_week: None });
        rt(Recurrence { pattern: RecurrencePattern::MonthlyByWeekday { week: 1, days: ex_pim::WEEKDAYS.to_vec() }, interval: 1, range: range.clone(), first_day_of_week: None });
        rt(Recurrence { pattern: RecurrencePattern::MonthlyByWeekday { week: 5, days: ex_pim::WEEKEND_DAYS.to_vec() }, interval: 1, range: range.clone(), first_day_of_week: None });
        rt(Recurrence { pattern: RecurrencePattern::YearlyByDate { month: 2, day: 29 }, interval: 1, range: range.clone(), first_day_of_week: None });
        rt(Recurrence { pattern: RecurrencePattern::YearlyByWeekday { month: 10, week: 5, days: vec![Weekday::Sunday] }, interval: 1, range, first_day_of_week: None });
        let until = Utc.with_ymd_and_hms(2027, 6, 30, 0, 0, 0).unwrap();
        rt(Recurrence { pattern: RecurrencePattern::Daily, interval: 1, range: RecurrenceRange::Until { date: until }, first_day_of_week: None });
    }

    #[test]
    fn unsupported_rules_are_reported() {
        let zone = Zone::utc();
        for text in ["FREQ=YEARLY;BYMONTH=1,7", "FREQ=MONTHLY;BYMONTHDAY=1,15", "FREQ=MONTHLY;BYDAY=2MO,3TU", "FREQ=MONTHLY;BYDAY=5MO", "FREQ=DAILY;BYDAY=MO", "FREQ=MONTHLY;BYDAY=MO,TU"] {
            let r = super::super::rule::parse_rrule(text).unwrap();
            assert!(matches!(rule_to_pim(&r, start(), &zone), Err(Error::Unsupported(_))), "{text}");
        }
    }

    #[test]
    fn outlook_style_weekday_rule() {
        let r = super::super::rule::parse_rrule("FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1").unwrap();
        let p = rule_to_pim(&r, start(), &Zone::utc()).unwrap();
        assert_eq!(p.pattern, RecurrencePattern::MonthlyByWeekday { week: 5, days: ex_pim::WEEKDAYS.to_vec() });
    }

    #[test]
    fn defaults_come_from_the_start() {
        let zone = Zone::utc();
        let weekly = super::super::rule::parse_rrule("FREQ=WEEKLY").unwrap();
        assert_eq!(rule_to_pim(&weekly, start(), &zone).unwrap().pattern, RecurrencePattern::Weekly { days: vec![Weekday::Friday] });
        let yearly = super::super::rule::parse_rrule("FREQ=YEARLY").unwrap();
        assert_eq!(rule_to_pim(&yearly, start(), &zone).unwrap().pattern, RecurrencePattern::YearlyByDate { month: 12, day: 4 });
    }

    #[test]
    fn until_forms() {
        let d = Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap();
        assert_eq!(until_from_pim(d), Until::Date(d.date_naive()));
        let end = Utc.with_ymd_and_hms(2026, 12, 31, 23, 59, 59).unwrap();
        assert_eq!(until_from_pim(end), Until::Date(d.date_naive()));
        let t = Utc.with_ymd_and_hms(2026, 12, 31, 8, 0, 0).unwrap();
        assert_eq!(until_from_pim(t), Until::Utc(t));
    }
}
