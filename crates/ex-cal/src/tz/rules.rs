//! Rule-based zones: evaluation of [`ZoneRules`] and derivation of rules from an IANA zone.

use super::{Transition, Zone, days_in_month};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone as _, Utc};
use ex_pim::{Weekday, ZoneRule, ZoneRules, ZoneTransition};

#[derive(Debug)]
pub struct RuleZone {
    pub name: String,
    pub source: ZoneRules,
    pub(crate) rules: Vec<ZoneRule>,
}

pub(crate) fn weekday_index(w: Weekday) -> u32 {
    w as u32
}

/// Local date and time a yearly transition happens in `year`.
pub fn transition_local(t: &ZoneTransition, year: i32) -> Option<NaiveDateTime> {
    let secs = i64::from(t.hour) * 3600 + i64::from(t.minute) * 60 + i64::from(t.second);
    let date = if let (Some(y), Some(d)) = (t.year, t.day) {
        // Absolute transitions apply to their own year; for other years use the same month and day.
        let _ = y;
        NaiveDate::from_ymd_opt(year, u32::from(t.month), u32::from(d).min(days_in_month(year, u32::from(t.month))))?
    } else {
        let month = u32::from(t.month);
        if !(1..=12).contains(&month) {
            return None;
        }
        let dim = days_in_month(year, month);
        let first = NaiveDate::from_ymd_opt(year, month, 1)?;
        let wd = weekday_index(t.weekday);
        let first_wd = first.weekday().num_days_from_sunday();
        let first_hit = 1 + (wd + 7 - first_wd) % 7;
        let day = if t.week >= 5 {
            let mut d = first_hit;
            while d + 7 <= dim {
                d += 7;
            }
            d
        } else {
            (first_hit + (u32::from(t.week.max(1)) - 1) * 7).min(dim)
        };
        NaiveDate::from_ymd_opt(year, month, day)?
    };
    Some(date.and_hms_opt(0, 0, 0)? + Duration::seconds(secs))
}

impl RuleZone {
    pub fn new(src: &ZoneRules) -> RuleZone {
        let mut rules = src.rules.clone();
        rules.sort_by_key(|r| r.from_year);
        RuleZone { name: src.name.clone(), source: src.clone(), rules }
    }

    fn rule_for_year(&self, year: i32) -> Option<&ZoneRule> {
        self.rules.iter().rev().find(|r| r.from_year <= year).or(self.rules.first())
    }

    /// `(std_east, dst_east)` offsets in seconds for the year of `n`.
    pub(crate) fn offsets_near(&self, n: NaiveDateTime) -> (i32, i32) {
        match self.rule_for_year(n.year()) {
            None => (0, 0),
            Some(r) => {
                let std = -(r.bias + r.standard_bias) * 60;
                let dst = if r.daylight_start.is_some() && r.standard_start.is_some() { -(r.bias + r.daylight_bias) * 60 } else { std };
                (std, dst)
            }
        }
    }

    /// UTC instants of the (daylight start, standard start) transitions in `year`.
    fn year_transitions(&self, year: i32) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let r = self.rule_for_year(year)?;
        let ds = transition_local(r.daylight_start.as_ref()?, year)?;
        let ss = transition_local(r.standard_start.as_ref()?, year)?;
        // Daylight start is expressed in standard time, standard start in daylight time.
        let ds_utc = ds + Duration::minutes(i64::from(r.bias + r.standard_bias));
        let ss_utc = ss + Duration::minutes(i64::from(r.bias + r.daylight_bias));
        Some((Utc.from_utc_datetime(&ds_utc), Utc.from_utc_datetime(&ss_utc)))
    }

    /// `(offset east in seconds, is_dst)` at `t`.
    pub(crate) fn offset_at(&self, t: DateTime<Utc>) -> (i32, bool) {
        let probe = t.naive_utc();
        let Some(first) = self.rule_for_year(probe.year()) else { return (0, false) };
        let std_guess = -(first.bias + first.standard_bias) * 60;
        let year = (probe + Duration::seconds(i64::from(std_guess))).year();
        let Some(r) = self.rule_for_year(year) else { return (0, false) };
        let std = -(r.bias + r.standard_bias) * 60;
        let dst = -(r.bias + r.daylight_bias) * 60;
        let Some((ds, ss)) = self.year_transitions(year) else { return (std, false) };
        let in_dst = if ds < ss { t >= ds && t < ss } else { t < ss || t >= ds };
        if in_dst { (dst, true) } else { (std, false) }
    }

    pub(crate) fn transitions(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<Transition> {
        let mut out = vec![];
        for year in from.year() - 1..=to.year() + 1 {
            let Some((ds, ss)) = self.year_transitions(year) else { continue };
            for (at, dst_after) in [(ds, true), (ss, false)] {
                if at >= from && at < to {
                    let before = self.offset_at(at - Duration::seconds(1)).0;
                    let after = self.offset_at(at).0;
                    if before != after {
                        out.push(Transition { at, offset_before: before, offset_after: after, dst_after });
                    }
                }
            }
        }
        out.sort_by_key(|t| t.at);
        out
    }
}

fn to_zone_transition(local: NaiveDateTime) -> ZoneTransition {
    let dim = days_in_month(local.year(), local.month());
    let day = local.day();
    let week = if day + 7 > dim { 5 } else { ((day - 1) / 7 + 1) as u8 };
    let wd = ex_pim::ALL_DAYS[local.weekday().num_days_from_sunday() as usize];
    use chrono::Timelike;
    ZoneTransition { month: local.month() as u8, week, weekday: wd, hour: local.hour() as u8, minute: local.minute() as u8, second: local.second() as u8, year: None, day: None }
}

/// The yearly rules an IANA (or any) zone has around `year`, in the common representation.
/// Zones without DST give a rule without transitions; zones whose transitions are not a yearly pair give the
/// offset at the middle of the year.
pub fn rules_from_zone(zone: &Zone, year: i32) -> ZoneRules {
    let name = zone.windows_name().unwrap_or_else(|| zone.name());
    let daylight_name = match name.strip_suffix(" Standard Time") {
        Some(base) => format!("{base} Daylight Time"),
        None => name.clone(),
    };
    let start = Utc.with_ymd_and_hms(year, 1, 1, 0, 0, 0).unwrap();
    let end = Utc.with_ymd_and_hms(year + 1, 1, 1, 0, 0, 0).unwrap();
    let trs = zone.transitions(start, end);
    let mut rule = ZoneRule::default();
    let jan = zone.offset_at(start);
    let jul = zone.offset_at(Utc.with_ymd_and_hms(year, 7, 1, 0, 0, 0).unwrap());
    let dst_pair = (trs.len() == 2).then(|| (trs.iter().find(|t| t.dst_after), trs.iter().find(|t| !t.dst_after)));
    match dst_pair {
        Some((Some(ds), Some(ss))) => {
            let std = ss.offset_after;
            let dst = ds.offset_after;
            rule.bias = -std / 60;
            rule.standard_bias = 0;
            rule.daylight_bias = -(dst - std) / 60;
            rule.daylight_start = Some(to_zone_transition(ds.at.naive_utc() + Duration::seconds(i64::from(ds.offset_before))));
            rule.standard_start = Some(to_zone_transition(ss.at.naive_utc() + Duration::seconds(i64::from(ss.offset_before))));
        }
        _ => {
            let off = if trs.is_empty() { jan } else { jul };
            rule.bias = -off / 60;
        }
    }
    ZoneRules { name: name.clone(), standard_name: name.clone(), daylight_name, rules: vec![rule] }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us_rules() -> ZoneRules {
        // Pacific Standard Time: DST second Sunday of March 02:00, ends first Sunday of November 02:00.
        ZoneRules {
            name: "Pacific Standard Time".into(),
            standard_name: "Pacific Standard Time".into(),
            daylight_name: "Pacific Daylight Time".into(),
            rules: vec![ZoneRule {
                from_year: 0,
                bias: 480,
                standard_bias: 0,
                daylight_bias: -60,
                standard_start: Some(ZoneTransition { month: 11, week: 1, weekday: Weekday::Sunday, hour: 2, minute: 0, second: 0, year: None, day: None }),
                daylight_start: Some(ZoneTransition { month: 3, week: 2, weekday: Weekday::Sunday, hour: 2, minute: 0, second: 0, year: None, day: None }),
            }],
        }
    }

    fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
    }

    #[test]
    fn rule_zone_matches_iana_us() {
        let rz = Zone::from_rules(&us_rules());
        let la = Zone::iana("America/Los_Angeles").unwrap();
        for t in [utc(2026, 1, 1, 0, 0), utc(2026, 3, 8, 9, 59), utc(2026, 3, 8, 10, 0), utc(2026, 7, 4, 0, 0), utc(2026, 11, 1, 8, 59), utc(2026, 11, 1, 9, 0), utc(2026, 12, 31, 23, 59)] {
            assert_eq!(rz.offset_at(t), la.offset_at(t), "{t}");
        }
        let n = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap().and_hms_opt(2, 30, 0).unwrap();
        assert_eq!(rz.local_to_utc(n), la.local_to_utc(n));
        let n = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap().and_hms_opt(1, 30, 0).unwrap();
        assert_eq!(rz.local_to_utc(n), la.local_to_utc(n));
        assert_eq!(rz.transitions(utc(2026, 1, 1, 0, 0), utc(2027, 1, 1, 0, 0)).len(), 2);
    }

    #[test]
    fn southern_hemisphere_rules() {
        // AUS Eastern: DST first Sunday of October 02:00, ends first Sunday of April 03:00.
        let r = ZoneRules {
            name: "AUS Eastern Standard Time".into(),
            rules: vec![ZoneRule {
                bias: -600,
                daylight_bias: -60,
                standard_start: Some(ZoneTransition { month: 4, week: 1, weekday: Weekday::Sunday, hour: 3, minute: 0, second: 0, year: None, day: None }),
                daylight_start: Some(ZoneTransition { month: 10, week: 1, weekday: Weekday::Sunday, hour: 2, minute: 0, second: 0, year: None, day: None }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let rz = Zone::from_rules(&r);
        let syd = Zone::iana("Australia/Sydney").unwrap();
        for t in [utc(2026, 1, 1, 0, 0), utc(2026, 4, 4, 15, 59), utc(2026, 4, 4, 16, 0), utc(2026, 7, 4, 0, 0), utc(2026, 10, 3, 15, 59), utc(2026, 10, 3, 16, 0), utc(2026, 12, 31, 23, 59)] {
            assert_eq!(rz.offset_at(t), syd.offset_at(t), "{t}");
        }
    }

    #[test]
    fn derives_rules_from_iana() {
        let r = rules_from_zone(&Zone::iana("Europe/Berlin").unwrap(), 2026);
        assert_eq!(r.name, "W. Europe Standard Time");
        assert_eq!(r.daylight_name, "W. Europe Daylight Time");
        let rule = &r.rules[0];
        assert_eq!((rule.bias, rule.standard_bias, rule.daylight_bias), (-60, 0, -60));
        let ds = rule.daylight_start.unwrap();
        assert_eq!((ds.month, ds.week, ds.weekday, ds.hour), (3, 5, Weekday::Sunday, 2));
        let ss = rule.standard_start.unwrap();
        assert_eq!((ss.month, ss.week, ss.weekday, ss.hour), (10, 5, Weekday::Sunday, 3));
        let r = rules_from_zone(&Zone::iana("Asia/Tokyo").unwrap(), 2026);
        assert_eq!(r.rules[0].bias, -540);
        assert!(r.rules[0].daylight_start.is_none());
        let la = rules_from_zone(&Zone::iana("America/Los_Angeles").unwrap(), 2026);
        assert_eq!(la.rules[0].daylight_start.unwrap().week, 2);
        assert_eq!(la.rules[0].standard_start.unwrap().week, 1);
    }

    #[test]
    fn nth_weekday_math() {
        let t = ZoneTransition { month: 2, week: 5, weekday: Weekday::Sunday, hour: 1, minute: 30, second: 0, year: None, day: None };
        assert_eq!(transition_local(&t, 2028).unwrap().to_string(), "2028-02-27 01:30:00");
        let t = ZoneTransition { month: 10, week: 4, weekday: Weekday::Friday, hour: 24, minute: 0, second: 0, year: None, day: None };
        assert_eq!(transition_local(&t, 2026).unwrap().to_string(), "2026-10-24 00:00:00");
    }
}
