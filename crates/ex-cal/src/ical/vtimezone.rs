//! `VTIMEZONE` <-> time-zone rules.

use super::lex::{Component, Property};
use super::model::DateValue;
use crate::recur::{Freq, RRule, Until, parse_rrule};
use crate::tz::Zone;
use chrono::{DateTime, Datelike, Duration, NaiveDateTime, Timelike, Utc};
use ex_pim::{ALL_DAYS, ZoneRule, ZoneRules, ZoneTransition};

fn parse_offset(s: &str) -> Option<i32> {
    let s = s.trim();
    let (sign, d) = match s.as_bytes().first()? {
        b'-' => (-1, &s[1..]),
        b'+' => (1, &s[1..]),
        _ => (1, s),
    };
    if !(d.len() == 4 || d.len() == 6) || !d.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let h: i32 = d[..2].parse().ok()?;
    let m: i32 = d[2..4].parse().ok()?;
    let sec: i32 = if d.len() == 6 { d[4..6].parse().ok()? } else { 0 };
    Some(sign * (h * 3600 + m * 60 + sec))
}

fn format_offset(secs: i32) -> String {
    let sign = if secs < 0 { '-' } else { '+' };
    let a = secs.abs();
    if a % 60 == 0 { format!("{sign}{:02}{:02}", a / 3600, a % 3600 / 60) } else { format!("{sign}{:02}{:02}{:02}", a / 3600, a % 3600 / 60, a % 60) }
}

struct Observance {
    dst: bool,
    start: NaiveDateTime,
    to: i32,
    rule: Option<(u8, u8, ex_pim::Weekday)>,
    until: Option<NaiveDateTime>,
    rdates: Vec<NaiveDateTime>,
}

fn local_of(v: DateValue) -> Option<NaiveDateTime> {
    match v {
        DateValue::Floating(l) | DateValue::Zoned { local: l, .. } => Some(l),
        DateValue::Utc(t) => Some(t.naive_utc()),
        DateValue::Date(d) => d.and_hms_opt(0, 0, 0),
    }
}

/// (month, week 1..=5, weekday) of a yearly "n-th weekday" rule.
fn nth_rule(r: &RRule) -> Option<(u8, u8, ex_pim::Weekday)> {
    if r.freq != Freq::Yearly || r.by_month.len() != 1 || r.by_day.len() != 1 {
        return None;
    }
    let b = r.by_day[0];
    let week = if b.nth != 0 {
        match b.nth {
            -1 => 5,
            n @ 1..=4 => n as u8,
            _ => return None,
        }
    } else {
        // "BYMONTHDAY=25..31;BYDAY=SU" style.
        let min = *r.by_month_day.iter().min()?;
        match min {
            1 => 1,
            8 => 2,
            15 => 3,
            22 => 4,
            23..=25 => 5,
            _ => return None,
        }
    };
    Some((r.by_month[0], week, b.weekday))
}

fn observances(vt: &Component) -> Vec<Observance> {
    let mut out = vec![];
    for c in &vt.children {
        let dst = match c.name.as_str() {
            "STANDARD" => false,
            "DAYLIGHT" => true,
            _ => continue,
        };
        let Some(start) = c.prop("DTSTART").and_then(DateValue::parse).and_then(local_of) else { continue };
        let Some(to) = c.prop("TZOFFSETTO").and_then(|p| parse_offset(&p.value)) else { continue };
        let mut rule = None;
        let mut until = None;
        if let Some(Ok(r)) = c.prop("RRULE").map(|p| parse_rrule(&p.value)) {
            rule = nth_rule(&r);
            until = match r.until {
                Some(Until::Utc(t)) => Some(t.naive_utc()),
                Some(Until::Local(l)) => Some(l),
                Some(Until::Date(d)) => d.and_hms_opt(23, 59, 59),
                None => None,
            };
        }
        let rdates = c.props_named("RDATE").flat_map(|p| p.value.split(',').filter_map(|v| DateValue::parse_str(v, p.param("VALUE"), None)).filter_map(local_of).collect::<Vec<_>>()).collect();
        out.push(Observance { dst, start, to, rule, until, rdates });
    }
    out
}

fn transition(month: u8, week: u8, weekday: ex_pim::Weekday, at: NaiveDateTime) -> ZoneTransition {
    ZoneTransition { month, week, weekday, hour: at.hour() as u8, minute: at.minute() as u8, second: at.second() as u8, year: None, day: None }
}

/// Rules of a `VTIMEZONE` component, named after its `TZID`.
pub fn rules_from_vtimezone(vt: &Component) -> Option<ZoneRules> {
    let name = vt.prop("TZID").map(|p| p.value.trim().to_owned()).unwrap_or_default();
    let obs = observances(vt);
    if obs.is_empty() {
        return None;
    }
    // Current recurring observance of each kind: no end, else the latest end.
    let current = |dst: bool| obs.iter().filter(|o| o.dst == dst && o.rule.is_some()).max_by_key(|o| o.until.unwrap_or(NaiveDateTime::MAX));
    let (std, dst) = (current(false), current(true));
    let mut zr = ZoneRules { name: name.clone(), standard_name: name.clone(), daylight_name: name, rules: vec![] };
    if let (Some(s), Some(d)) = (std, dst) {
        let (sm, sw, swd) = s.rule?;
        let (dm, dw, dwd) = d.rule?;
        zr.rules.push(ZoneRule {
            from_year: 0,
            bias: -s.to / 60,
            standard_bias: 0,
            daylight_bias: -(d.to - s.to) / 60,
            standard_start: Some(transition(sm, sw, swd, s.start)),
            daylight_start: Some(transition(dm, dw, dwd, d.start)),
        });
        return Some(zr);
    }
    // Observances listed as single onsets (DTSTART + RDATE): one absolute rule per year.
    let mut onsets: Vec<(NaiveDateTime, bool, i32)> = vec![];
    for o in &obs {
        onsets.push((o.start, o.dst, o.to));
        onsets.extend(o.rdates.iter().map(|r| (*r, o.dst, o.to)));
    }
    onsets.sort();
    let has_dst = onsets.iter().any(|o| o.1);
    if !has_dst || onsets.len() < 2 {
        let last = onsets.iter().rev().find(|o| !o.1).or(onsets.last())?;
        zr.rules.push(ZoneRule { bias: -last.2 / 60, ..Default::default() });
        return Some(zr);
    }
    let mut years: Vec<i32> = onsets.iter().map(|o| o.0.year()).collect();
    years.dedup();
    for y in years {
        let std = onsets.iter().rev().find(|o| o.0.year() == y && !o.1);
        let dst = onsets.iter().rev().find(|o| o.0.year() == y && o.1);
        if let (Some(s), Some(d)) = (std, dst) {
            let abs = |at: NaiveDateTime| ZoneTransition { month: at.month() as u8, week: 1, weekday: ALL_DAYS[at.weekday().num_days_from_sunday() as usize], hour: at.hour() as u8, minute: at.minute() as u8, second: at.second() as u8, year: Some(at.year()), day: Some(at.day() as u8) };
            zr.rules.push(ZoneRule { from_year: if zr.rules.is_empty() { 0 } else { y }, bias: -s.2 / 60, standard_bias: 0, daylight_bias: -(d.2 - s.2) / 60, standard_start: Some(abs(s.0)), daylight_start: Some(abs(d.0)) });
        }
    }
    if zr.rules.is_empty() {
        let last = onsets.last()?;
        zr.rules.push(ZoneRule { bias: -last.2 / 60, ..Default::default() });
    }
    Some(zr)
}

/// The zone a `VTIMEZONE` stands for: the IANA zone named in `X-LIC-LOCATION` (libical, Thunderbird, Apple)
/// when the rules agree with it, else the rules matched to an IANA zone, else the rules themselves.
pub fn zone_from_vtimezone(vt: &Component) -> Option<Zone> {
    let rules = rules_from_vtimezone(vt)?;
    let matched = Zone::from_rules_matched(&rules);
    if let Some(loc) = vt.prop("X-LIC-LOCATION").and_then(|p| Zone::resolve(p.value.trim())) {
        // Trust the location only when it behaves like the rules do today.
        let rz = Zone::from_rules(&rules);
        let probe = |z: &Zone| (1..=12).map(|m| z.offset_at(chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, m, 15, 12, 0, 0).unwrap())).collect::<Vec<_>>();
        if probe(&loc) == probe(&rz) {
            return Some(loc);
        }
    }
    Some(matched)
}

/// Builds a `VTIMEZONE` for `zone` valid for dates in `[year_from, year_to]` (and, through the recurrence rules
/// of the last observances, beyond).
pub fn vtimezone_for(zone: &Zone, tzid: &str, year_from: i32, year_to: i32) -> Component {
    let mut vt = Component::new("VTIMEZONE");
    vt.props.push(Property::new("TZID", tzid));
    let from = chrono::TimeZone::with_ymd_and_hms(&Utc, year_from.clamp(1900, 2100), 1, 1, 0, 0, 0).unwrap();
    let to = chrono::TimeZone::with_ymd_and_hms(&Utc, (year_to + 2).clamp(1902, 2102), 1, 1, 0, 0, 0).unwrap();
    let trs = zone.transitions(from, to);
    let fmt = |l: NaiveDateTime| l.format("%Y%m%dT%H%M%S").to_string();
    if trs.is_empty() {
        let off = zone.offset_at(from);
        let mut s = Component::new("STANDARD");
        s.props.push(Property::new("DTSTART", "16010101T000000"));
        s.props.push(Property::new("TZOFFSETFROM", format_offset(off)));
        s.props.push(Property::new("TZOFFSETTO", format_offset(off)));
        let mut d = Component::new("DAYLIGHT");
        d.props = s.props.clone();
        vt.children.push(s);
        vt.children.push(d);
        return vt;
    }
    #[derive(PartialEq, Clone)]
    struct Shape {
        dst: bool,
        month: u32,
        nth: i32,
        weekday: u32,
        time: (u32, u32, u32),
        from: i32,
        to: i32,
    }
    struct Onset {
        shape: Shape,
        local: NaiveDateTime,
        at: DateTime<Utc>,
    }
    let onsets: Vec<Onset> = trs
        .iter()
        .map(|t| {
            let local = t.at.naive_utc() + Duration::seconds(i64::from(t.offset_before));
            let d = local.day() as i32;
            let dim = crate::tz::days_in_month(local.year(), local.month()) as i32;
            let nth = if d + 7 > dim { -1 } else { (d - 1) / 7 + 1 };
            Onset { shape: Shape { dst: t.dst_after, month: local.month(), nth, weekday: local.weekday().num_days_from_sunday(), time: (local.hour(), local.minute(), local.second()), from: t.offset_before, to: t.offset_after }, local, at: t.at }
        })
        .collect();
    // Group consecutive onsets of one kind with the same shape.
    for kind in [false, true] {
        let list: Vec<&Onset> = onsets.iter().filter(|o| o.shape.dst == kind).collect();
        let mut groups: Vec<Vec<&Onset>> = vec![];
        for o in list {
            match groups.last_mut() {
                Some(g) if g[0].shape == o.shape => g.push(o),
                _ => groups.push(vec![o]),
            }
        }
        let n = groups.len();
        for (gi, g) in groups.into_iter().enumerate() {
            let first = g[0];
            let mut c = Component::new(if kind { "DAYLIGHT" } else { "STANDARD" });
            let last_group = gi + 1 == n;
            // A zone whose rule never changed starts in 1601, like the registry rules Exchange writes.
            let start = if n == 1 { first.local.with_year(1601).and_then(|l| l.with_month(1)).and_then(|l| l.with_day(1)).unwrap_or(first.local) } else { first.local };
            c.props.push(Property::new("DTSTART", fmt(start)));
            c.props.push(Property::new("TZOFFSETFROM", format_offset(first.shape.from)));
            c.props.push(Property::new("TZOFFSETTO", format_offset(first.shape.to)));
            if g.len() > 1 || last_group {
                let wd = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"][first.shape.weekday as usize];
                let mut r = format!("FREQ=YEARLY;INTERVAL=1;BYDAY={}{};BYMONTH={}", first.shape.nth, wd, first.shape.month);
                if !last_group {
                    r += &format!(";UNTIL={}", g.last().unwrap().at.format("%Y%m%dT%H%M%SZ"));
                }
                c.props.push(Property::new("RRULE", r));
            }
            vt.children.push(c);
        }
    }
    // STANDARD observances first, each kind in time order.
    vt.children.sort_by_key(|c| (c.name == "DAYLIGHT", c.prop("DTSTART").map(|p| p.value.clone()).unwrap_or_default()));
    vt
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::lex;

    const OUTLOOK_BERLIN: &str = "BEGIN:VTIMEZONE\r\nTZID:W. Europe Standard Time\r\nBEGIN:STANDARD\r\nDTSTART:16011028T030000\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:16010325T020000\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\n";

    #[test]
    fn outlook_vtimezone_becomes_rules_and_matches_berlin() {
        let vt = &lex::parse(OUTLOOK_BERLIN).unwrap()[0];
        let r = rules_from_vtimezone(vt).unwrap();
        assert_eq!(r.rules[0].bias, -60);
        assert_eq!(r.rules[0].daylight_bias, -60);
        assert_eq!(r.rules[0].daylight_start.unwrap().month, 3);
        assert_eq!(r.rules[0].standard_start.unwrap().hour, 3);
        assert_eq!(zone_from_vtimezone(vt).unwrap().name(), "Europe/Berlin");
    }

    #[test]
    fn custom_vtimezone_without_a_known_name_is_evaluated_by_rules() {
        let text = OUTLOOK_BERLIN.replace("+0100", "+0145").replace("W. Europe Standard Time", "Customized Time Zone");
        let vt = &lex::parse(&text).unwrap()[0];
        let z = zone_from_vtimezone(vt).unwrap();
        assert_eq!(z.iana_name(), None);
        assert_eq!(z.offset_at(chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 15, 0, 0, 0).unwrap()), 105 * 60);
    }

    #[test]
    fn rdate_only_vtimezone() {
        let text = "BEGIN:VTIMEZONE\r\nTZID:X\r\nBEGIN:STANDARD\r\nDTSTART:20251026T030000\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nRDATE:20261025T030000,20271031T030000\r\nEND:STANDARD\r\nBEGIN:DAYLIGHT\r\nDTSTART:20260329T020000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nRDATE:20270328T020000\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\n";
        let vt = &lex::parse(text).unwrap()[0];
        let r = rules_from_vtimezone(vt).unwrap();
        assert!(r.rules.len() >= 2);
        let z = Zone::from_rules(&r);
        let t = |y, m, d, h| chrono::TimeZone::with_ymd_and_hms(&Utc, y, m, d, h, 0, 0).unwrap();
        assert_eq!(z.offset_at(t(2026, 7, 1, 0)), 7200);
        assert_eq!(z.offset_at(t(2026, 12, 1, 0)), 3600);
        assert_eq!(z.offset_at(t(2027, 7, 1, 0)), 7200);
    }

    #[test]
    fn fixed_offset_vtimezone() {
        let text = "BEGIN:VTIMEZONE\r\nTZID:Asia/Tokyo\r\nBEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:+0900\r\nTZOFFSETTO:+0900\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n";
        let vt = &lex::parse(text).unwrap()[0];
        let r = rules_from_vtimezone(vt).unwrap();
        assert_eq!(r.rules[0].bias, -540);
        assert_eq!(zone_from_vtimezone(vt).unwrap().name(), "Asia/Tokyo");
        assert!(rules_from_vtimezone(&Component::new("VTIMEZONE")).is_none());
    }

    #[test]
    fn generated_vtimezone_parses_back_to_the_same_zone() {
        for name in ["Europe/Berlin", "America/New_York", "Australia/Sydney", "Asia/Tokyo", "Europe/London", "Pacific/Auckland"] {
            let z = Zone::iana(name).unwrap();
            let vt = vtimezone_for(&z, name, 2026, 2027);
            let text = lex::write(&vt);
            let back = &lex::parse(&text).unwrap()[0];
            let rules = rules_from_vtimezone(back).unwrap();
            let rz = Zone::from_rules(&rules);
            for m in 1..=12 {
                let t = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, m, 20, 6, 0, 0).unwrap();
                assert_eq!(rz.offset_at(t), z.offset_at(t), "{name} month {m}");
            }
            assert_eq!(zone_from_vtimezone(back).unwrap().name(), name);
        }
        let be = lex::write(&vtimezone_for(&Zone::iana("Europe/Berlin").unwrap(), "Europe/Berlin", 2026, 2026));
        assert!(be.contains("RRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=3"), "{be}");
        assert!(be.find("STANDARD").unwrap() < be.find("DAYLIGHT").unwrap(), "{be}");
        assert!(be.contains("DTSTART:16010101T020000"), "{be}");
        assert!(be.contains("TZOFFSETFROM:+0100"));
        assert!(!be.contains("X-LIC-LOCATION") && !be.contains("TZNAME"), "{be}");
    }

    #[test]
    fn zone_without_daylight_time_writes_both_observances() {
        let text = lex::write(&vtimezone_for(&Zone::iana("Asia/Tokyo").unwrap(), "Asia/Tokyo", 2026, 2027));
        assert!(text.contains("BEGIN:STANDARD") && text.contains("BEGIN:DAYLIGHT"), "{text}");
        assert!(!text.contains("RRULE"), "{text}");
        assert!(text.find("STANDARD").unwrap() < text.find("DAYLIGHT").unwrap());
    }

    #[test]
    fn rule_changes_become_separate_observances() {
        // US rules changed in 2007.
        let z = Zone::iana("America/New_York").unwrap();
        let text = lex::write(&vtimezone_for(&z, "America/New_York", 2005, 2009));
        assert!(text.contains("UNTIL="), "{text}");
        let back = &lex::parse(&text).unwrap()[0];
        let obs = observances(back);
        assert!(obs.len() >= 4);
    }

    #[test]
    fn offsets() {
        assert_eq!(parse_offset("+0530"), Some(19800));
        assert_eq!(parse_offset("-083045"), Some(-(8 * 3600 + 30 * 60 + 45)));
        assert_eq!(parse_offset("bogus"), None);
        assert_eq!(format_offset(-19800), "-0530");
    }
}
