//! The resource's working hours as the booking attendant reads them: its time zone and the
//! `ScheduleOnlyDuringWorkHours` test. The configuration itself is `ex_store::Store::working_hours`.

use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};
use ex_cal::{Zone, booking::WorkingPeriod};
use ex_pim::{ZoneRule, ZoneRules, ZoneTransition};
use ex_store::{WorkHoursZone, WorkingHours, work_days};

const WEEK: [(u8, Weekday); 7] = [
    (work_days::SUNDAY, Weekday::Sun),
    (work_days::MONDAY, Weekday::Mon),
    (work_days::TUESDAY, Weekday::Tue),
    (work_days::WEDNESDAY, Weekday::Wed),
    (work_days::THURSDAY, Weekday::Thu),
    (work_days::FRIDAY, Weekday::Fri),
    (work_days::SATURDAY, Weekday::Sat),
];

fn weekday(n: i16) -> ex_pim::Weekday {
    use ex_pim::Weekday as W;
    match n {
        1 => W::Monday,
        2 => W::Tuesday,
        3 => W::Wednesday,
        4 => W::Thursday,
        5 => W::Friday,
        6 => W::Saturday,
        _ => W::Sunday,
    }
}

/// A stored transition (`Time`, `Date` as `0000/MM/DD` with the week in the day place, weekday number).
fn transition(t: &ex_store::ZoneTransition) -> Option<ZoneTransition> {
    let mut d = t.date.split('/').map(|p| p.trim().parse::<u32>().unwrap_or(0));
    let (_, month, week) = (d.next(), d.next().unwrap_or(0), d.next().unwrap_or(0));
    if month == 0 || month > 12 {
        return None;
    }
    let mut hms = t.time.split(':').map(|p| p.trim().parse::<u8>().unwrap_or(0));
    Some(ZoneTransition {
        month: month as u8,
        week: week.clamp(1, 5) as u8,
        weekday: weekday(t.day_of_week),
        hour: hms.next().unwrap_or(0),
        minute: hms.next().unwrap_or(0),
        second: hms.next().unwrap_or(0),
        year: None,
        day: None,
    })
}

/// The time zone the working hours are expressed in.
// The zone of the stored name when its rules are the stored ones, otherwise a
// custom zone made from the stored rules. A name known to the zone database is taken as it is.
pub fn zone_of(z: &WorkHoursZone) -> Zone {
    if let Some(known) = Zone::resolve(&z.name) {
        return known;
    }
    let rules = ZoneRules {
        name: "Customized Time Zone".into(),
        rules: vec![ZoneRule { from_year: 0, bias: z.bias, standard_bias: z.standard.bias, daylight_bias: z.daylight.bias, standard_start: transition(&z.standard), daylight_start: transition(&z.daylight) }],
        ..Default::default()
    };
    Zone::from_rules(&rules)
}

/// What the attendant reads: the configured working hours (`None` when the mailbox has none: Exchange then skips
/// the working hours test and uses the server's zone) and the resource's time zone.
pub struct Hours {
    pub zone: Zone,
    pub period: Option<WorkingPeriod>,
    days: u8,
    start: u32,
    end: u32,
    work_zone: Zone,
}

impl Hours {
    pub fn load(w: Option<WorkingHours>) -> Hours {
        match w.filter(|w| !w.is_default) {
            Some(w) => {
                let zone = zone_of(&w.time_zone);
                let days = WEEK.iter().filter(|(b, _)| w.days & b != 0).map(|(_, d)| *d).collect();
                Hours {
                    zone: zone.clone(),
                    period: Some(WorkingPeriod { start_minutes: u32::from(w.start_minutes), end_minutes: u32::from(w.end_minutes), days }),
                    days: w.days,
                    start: u32::from(w.start_minutes),
                    end: u32::from(w.end_minutes),
                    work_zone: zone,
                }
            }
            None => Hours { zone: Zone::utc(), period: None, days: 0, start: 0, end: 0, work_zone: Zone::utc() },
        }
    }

    fn day_bit(&self, t: DateTime<Utc>) -> (u8, u32) {
        let l = self.work_zone.to_local(t);
        let bit = WEEK.iter().find(|(_, d)| *d == l.weekday()).map_or(0, |(b, _)| *b);
        (bit, l.hour() * 60 + l.minute())
    }

    /// Does the time span lie inside the working period?
    // Same day and both ends within start..=end minutes; a
    // span over midnight only when the period covers the whole day (00:00 to 23:59) on every day it touches.
    pub fn contains(&self, start: DateTime<Utc>, end: DateTime<Utc>) -> bool {
        let ((d1, m1), (d2, m2)) = (self.day_bit(start), self.day_bit(end));
        if d1 == d2 && d1 & self.days != 0 && (self.start..=self.end).contains(&m1) && (self.start..=self.end).contains(&m2) {
            return true;
        }
        if d1 != d2 && self.start == 0 && self.end >= 1439 {
            let mut d = d1;
            loop {
                if d & self.days == 0 {
                    return false;
                }
                if d == d2 {
                    return true;
                }
                d = if d == work_days::SATURDAY { work_days::SUNDAY } else { d << 1 };
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn hours(xml_zone: &str, days: &str, start: &str, end: &str) -> Hours {
        let xml = format!("<?xml version=\"1.0\"?><Root xmlns=\"WorkingHours.xsd\"><WorkHoursVersion1><TimeZone><Bias>0</Bias><Name>{xml_zone}</Name></TimeZone><TimeSlot><Start>{start}</Start><End>{end}</End></TimeSlot><WorkDays>{days}</WorkDays></WorkHoursVersion1></Root>");
        Hours::load(WorkingHours::parse_xml(xml.as_bytes()))
    }

    #[test]
    fn no_configuration_means_no_test_and_the_server_zone() {
        let h = Hours::load(Some(WorkingHours::default()));
        assert!(h.period.is_none());
        assert!(h.zone.is_utc());
    }

    #[test]
    fn a_span_is_inside_when_both_ends_are_on_a_working_day_between_the_hours() {
        let h = hours("UTC", "Monday Tuesday", "09:00:00", "17:00:00");
        let t = |d, hh, mm| Utc.with_ymd_and_hms(2030, 5, d, hh, mm, 0).unwrap(); // 2030-05-06 is a Monday
        assert!(h.contains(t(6, 9, 0), t(6, 17, 0)), "the limits are inside");
        assert!(!h.contains(t(6, 8, 59), t(6, 10, 0)));
        assert!(!h.contains(t(6, 16, 0), t(6, 17, 1)));
        assert!(!h.contains(t(8, 10, 0), t(8, 11, 0)), "Wednesday is no working day");
        assert!(!h.contains(t(6, 16, 0), t(7, 10, 0)), "a span over midnight needs an all-day period");
    }

    #[test]
    fn the_hours_are_read_in_their_own_zone() {
        // 09:00-17:00 Berlin (UTC+2 in May): 07:00-15:00 UTC.
        let h = hours("W. Europe Standard Time", "Monday", "09:00:00", "17:00:00");
        let t = |hh| Utc.with_ymd_and_hms(2030, 5, 6, hh, 0, 0).unwrap();
        assert!(h.contains(t(7), t(15)));
        assert!(!h.contains(t(6), t(8)));
        assert!(!h.contains(t(14), t(16)));
        assert_eq!(h.zone.to_local(t(7)).hour(), 9);
    }

    #[test]
    fn all_day_periods_span_midnight_over_working_days() {
        let h = hours("UTC", "Monday Tuesday Wednesday", "00:00:00", "23:59:00");
        let t = |d, hh| Utc.with_ymd_and_hms(2030, 5, d, hh, 0, 0).unwrap();
        assert!(h.contains(t(6, 22), t(8, 3)));
        assert!(!h.contains(t(8, 22), t(9, 3)), "Thursday is not a working day");
    }

    #[test]
    fn an_unknown_zone_name_builds_a_custom_zone_from_the_stored_rules() {
        let z = WorkHoursZone {
            name: "Nowhere Standard Time".into(),
            bias: -120,
            standard: ex_store::ZoneTransition { bias: 0, time: "03:00:00".into(), date: "0000/10/05".into(), day_of_week: 0 },
            daylight: ex_store::ZoneTransition { bias: -60, time: "02:00:00".into(), date: "0000/03/05".into(), day_of_week: 0 },
        };
        let zone = zone_of(&z);
        assert_eq!(zone.to_local(Utc.with_ymd_and_hms(2030, 1, 15, 10, 0, 0).unwrap()).hour(), 12);
        assert_eq!(zone.to_local(Utc.with_ymd_and_hms(2030, 7, 15, 10, 0, 0).unwrap()).hour(), 13);
    }
}
