//! Finding the IANA zone a rule-based definition describes.

use super::{Zone, windows};
use chrono::{DateTime, Duration, TimeZone as _, Utc};
use ex_pim::ZoneRules;

const FIRST_YEAR: i32 = 2015;
const LAST_YEAR: i32 = 2040;

/// Instants at which two zones must agree: mid-month noon of every month, plus both sides of every transition
/// of the rule zone.
fn samples(rz: &Zone) -> Vec<DateTime<Utc>> {
    let mut out = Vec::new();
    for y in FIRST_YEAR..=LAST_YEAR {
        for m in 1..=12 {
            out.push(Utc.with_ymd_and_hms(y, m, 15, 12, 0, 0).unwrap());
        }
    }
    let from = Utc.with_ymd_and_hms(FIRST_YEAR, 1, 1, 0, 0, 0).unwrap();
    let to = Utc.with_ymd_and_hms(LAST_YEAR + 1, 1, 1, 0, 0, 0).unwrap();
    for t in rz.transitions(from, to) {
        out.push(t.at - Duration::seconds(1));
        out.push(t.at);
        out.push(t.at + Duration::hours(1));
    }
    out
}

/// The IANA zone that has the same UTC offset as `rules` at every sample instant of 2015-2040, preferring the
/// zone the Windows name of `rules` maps to. `None` when no zone matches (the definition is custom, or uses
/// rules no real zone has had).
pub fn match_rules(rules: &ZoneRules) -> Option<String> {
    if rules.rules.is_empty() {
        return None;
    }
    let rz = Zone::from_rules(rules);
    let pts = samples(&rz);
    let expected: Vec<i32> = pts.iter().map(|t| rz.offset_at(*t)).collect();
    let fits = |name: &str| -> bool {
        let Some(z) = Zone::iana(name) else { return false };
        pts.iter().zip(&expected).all(|(t, e)| z.offset_at(*t) == *e)
    };
    // 1. Windows name given: its primary zone first, then the other zones of that name.
    let mut tried: Vec<&str> = vec![];
    if !rules.name.is_empty() {
        let mut c = windows::iana_candidates(&rules.name);
        if let Some(p) = windows::windows_to_iana(&rules.name) {
            c.retain(|z| *z != p);
            c.insert(0, p);
        }
        for z in c {
            tried.push(z);
            if fits(z) {
                return Some(z.to_owned());
            }
        }
        // IANA id given as the name.
        if Zone::iana(&rules.name).is_some() && fits(&rules.name) {
            return Some(rules.name.clone());
        }
    }
    // 2. Any zone of the mapping with a matching offset today; prefer primary (territory 001) zones.
    let first_year_std = rz.offset_at(Utc.with_ymd_and_hms(FIRST_YEAR, 1, 15, 12, 0, 0).unwrap());
    let mut best: Option<String> = None;
    for z in windows::all_iana() {
        if tried.contains(&z) {
            continue;
        }
        // Cheap pre-filter on the first sample.
        if Zone::iana(z).is_none_or(|zz| zz.offset_at(Utc.with_ymd_and_hms(FIRST_YEAR, 1, 15, 12, 0, 0).unwrap()) != first_year_std) {
            continue;
        }
        if fits(z) {
            best = Some(match best {
                // Keep the zone whose Windows mapping is a primary one.
                Some(b) if windows::windows_to_iana(windows::iana_to_windows(&b).unwrap_or("")) == Some(b.as_str()) => b,
                _ => z.to_owned(),
            });
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use ex_pim::{Weekday, ZoneRule, ZoneTransition};

    fn tr(month: u8, week: u8, hour: u8) -> Option<ZoneTransition> {
        Some(ZoneTransition { month, week, weekday: Weekday::Sunday, hour, minute: 0, second: 0, year: None, day: None })
    }

    #[test]
    fn matches_by_windows_name_and_by_rules_alone() {
        let berlin = ZoneRules {
            name: "W. Europe Standard Time".into(),
            rules: vec![ZoneRule { bias: -60, daylight_bias: -60, standard_start: tr(10, 5, 3), daylight_start: tr(3, 5, 2), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(match_rules(&berlin).as_deref(), Some("Europe/Berlin"));
        // Same rules, unknown name: some zone of the CET family matches.
        let anon = ZoneRules { name: "Contoso HQ".into(), ..berlin.clone() };
        let m = match_rules(&anon).unwrap();
        assert!(Zone::iana(&m).unwrap().offset_at(Utc.with_ymd_and_hms(2026, 7, 1, 0, 0, 0).unwrap()) == 7200, "{m}");
        let us = ZoneRules {
            name: "Eastern Standard Time".into(),
            rules: vec![ZoneRule { bias: 300, daylight_bias: -60, standard_start: tr(11, 1, 2), daylight_start: tr(3, 2, 2), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(match_rules(&us).as_deref(), Some("America/New_York"));
    }

    #[test]
    fn custom_rules_do_not_match() {
        let odd = ZoneRules {
            name: "Odd".into(),
            rules: vec![ZoneRule { bias: -77, daylight_bias: -45, standard_start: tr(9, 3, 5), daylight_start: tr(2, 1, 1), ..Default::default() }],
            ..Default::default()
        };
        assert_eq!(match_rules(&odd), None);
        assert_eq!(match_rules(&ZoneRules::default()), None);
    }

    #[test]
    fn derived_rules_match_back() {
        for name in ["Europe/London", "America/Chicago", "Australia/Sydney", "Asia/Tokyo", "Pacific/Auckland", "America/Sao_Paulo"] {
            let z = Zone::iana(name).unwrap();
            let r = z.to_rules(2026);
            let m = match_rules(&r).unwrap_or_else(|| panic!("no match for {name}"));
            let mz = Zone::iana(&m).unwrap();
            for mo in 1..=12 {
                let t = Utc.with_ymd_and_hms(2026, mo, 20, 3, 0, 0).unwrap();
                assert_eq!(mz.offset_at(t), z.offset_at(t), "{name} vs {m}");
            }
        }
    }
}
