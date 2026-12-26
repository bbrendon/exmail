//! EWS `TimeZoneDefinition` (StartTimeZone, EndTimeZone) <-> `ex_cal` zones.
//!
//! `MeetingTimeZone` is Exchange2007 only
//! (`MeetingTimeZoneProperty`: deprecated from 2010 on) and is not served.

use crate::xml::{NS_T, Node, Out};
use chrono::Datelike;
use ex_cal::Zone;
use ex_cal::tz::wire::{EwsPeriod, EwsTimeZoneDefinition, EwsTransition, EwsTransitionDate, EwsTransitionsGroup, from_ews_definition, to_ews_definition};
use ex_pim::{Weekday, ZoneRules};

/// Windows zone id, display name, standard offset in minutes (`GetServerTimeZones`, `TimeZoneDefinition@Name`).
pub const ZONES: &[(&str, &str, i32)] = &[
    ("UTC", "(UTC) Coordinated Universal Time", 0),
    ("GMT Standard Time", "(UTC) Dublin, Edinburgh, Lisbon, London", 0),
    ("W. Europe Standard Time", "(UTC+01:00) Amsterdam, Berlin, Bern, Rome, Stockholm, Vienna", 60),
    ("Central Europe Standard Time", "(UTC+01:00) Belgrade, Bratislava, Budapest, Ljubljana, Prague", 60),
    ("Romance Standard Time", "(UTC+01:00) Brussels, Copenhagen, Madrid, Paris", 60),
    ("Central European Standard Time", "(UTC+01:00) Sarajevo, Skopje, Warsaw, Zagreb", 60),
    ("FLE Standard Time", "(UTC+02:00) Helsinki, Kyiv, Riga, Sofia, Tallinn, Vilnius", 120),
    ("Russian Standard Time", "(UTC+03:00) Moscow, St. Petersburg", 180),
    ("India Standard Time", "(UTC+05:30) Chennai, Kolkata, Mumbai, New Delhi", 330),
    ("China Standard Time", "(UTC+08:00) Beijing, Chongqing, Hong Kong, Urumqi", 480),
    ("Tokyo Standard Time", "(UTC+09:00) Osaka, Sapporo, Tokyo", 540),
    ("AUS Eastern Standard Time", "(UTC+10:00) Canberra, Melbourne, Sydney", 600),
    ("Eastern Standard Time", "(UTC-05:00) Eastern Time (US & Canada)", -300),
    ("Central Standard Time", "(UTC-06:00) Central Time (US & Canada)", -360),
    ("Mountain Standard Time", "(UTC-07:00) Mountain Time (US & Canada)", -420),
    ("Pacific Standard Time", "(UTC-08:00) Pacific Time (US & Canada)", -480),
];

fn display_name(id: &str) -> String {
    ZONES.iter().find(|(z, ..)| *z == id).map_or_else(|| id.to_owned(), |(_, n, _)| (*n).to_owned())
}

/// `xs:duration` the way `TimeZoneDefinitionType.RenderXsDuration` writes it.
fn duration(minutes: i32) -> String {
    let neg = minutes < 0;
    let m = minutes.abs();
    let mut s = String::from(if neg { "-PT" } else { "PT" });
    if m / 60 != 0 || m == 0 {
        s.push_str(&format!("{}H", m / 60));
    }
    if m % 60 != 0 {
        s.push_str(&format!("{}M", m % 60));
    }
    s
}

/// Inverse of [`duration`] for the forms clients send (`PT2H`, `-PT1H30M`, `P0DT0H0M0.0S`).
fn parse_duration(s: &str) -> Option<i32> {
    let s = s.trim();
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let s = s.strip_prefix('P')?;
    let (days, time) = match s.split_once('T') {
        Some((d, t)) => (d, t),
        None => (s, ""),
    };
    let mut total = 0f64;
    if !days.is_empty() {
        total += days.strip_suffix('D')?.parse::<f64>().ok()? * 1440.0;
    }
    let mut num = String::new();
    for c in time.chars() {
        match c {
            'H' => total += num.parse::<f64>().ok()? * 60.0,
            'M' => total += num.parse::<f64>().ok()?,
            'S' => total += num.parse::<f64>().ok()? / 60.0,
            _ => {
                num.push(c);
                continue;
            }
        }
        num.clear();
    }
    let total = total.round() as i32;
    Some(if neg { -total } else { total })
}

fn target(o: &mut Out, kind: &str, id: &str) {
    o.el_attrs("t:To", &[("Kind", kind)], id);
}

fn write_transition(o: &mut Out, t: &EwsTransition) {
    match t.date {
        EwsTransitionDate::RecurringDay { month, weekday, occurrence } => {
            o.start("t:RecurringDayTransition", &[]);
            target(o, "Period", &t.to);
            o.el("t:TimeOffset", &duration(t.time_offset_minutes));
            o.el("t:Month", &month.to_string());
            o.el("t:DayOfWeek", weekday.name());
            o.el("t:Occurrence", &occurrence.to_string());
            o.end("t:RecurringDayTransition");
        }
        EwsTransitionDate::RecurringDate { month, day } => {
            o.start("t:RecurringDateTransition", &[]);
            target(o, "Period", &t.to);
            o.el("t:TimeOffset", &duration(t.time_offset_minutes));
            o.el("t:Month", &month.to_string());
            o.el("t:Day", &day.to_string());
            o.end("t:RecurringDateTransition");
        }
        EwsTransitionDate::Absolute { year, month, day } => {
            o.start("t:AbsoluteDateTransition", &[]);
            target(o, "Period", &t.to);
            o.el("t:DateTime", &format!("{year:04}-{month:02}-{day:02}T00:00:00"));
            o.end("t:AbsoluteDateTransition");
        }
    }
}

/// Writes `<t:{tag} Id=".." Name="..">` with periods and transitions. `id` is whatever the item stores (a
/// Windows or IANA name); an unknown name renders as UTC rules with that id. `rules` are the item's own rules
/// for a zone no database knows.
/// The id and display name a zone of an item is answered with (`StartTimeZoneId`, `TimeZone`).
pub fn id_and_name(id: &str) -> (String, String) {
    let win = Zone::resolve(id).and_then(|z| z.windows_name()).unwrap_or_else(|| id.to_owned());
    let name = display_name(&win);
    (win, name)
}

pub fn write_definition(o: &mut Out, tag: &str, id: &str, rules: Option<&ZoneRules>) {
    // Lab: the definition of a UTC item is the UTC rule (`Id` tzone://Microsoft/Utc, one period tzrule://Microsoft/UtcRule).
    if id.eq_ignore_ascii_case("UTC") || id.eq_ignore_ascii_case("tzone://Microsoft/Utc") {
        o.start(&format!("t:{tag}"), &[("Id", "tzone://Microsoft/Utc"), ("Name", "UTC")]);
        o.start("t:Periods", &[]);
        o.empty("t:Period", &[("Bias", "PT0H"), ("Name", "UTC rule"), ("Id", "tzrule://Microsoft/UtcRule")]);
        o.end("t:Periods");
        o.start("t:TransitionsGroups", &[]);
        o.start("t:TransitionsGroup", &[("Id", "0")]);
        o.start("t:Transition", &[]);
        target(o, "Period", "tzrule://Microsoft/UtcRule");
        o.end("t:Transition");
        o.end("t:TransitionsGroup");
        o.end("t:TransitionsGroups");
        o.start("t:Transitions", &[]);
        o.start("t:Transition", &[]);
        target(o, "Group", "0");
        o.end("t:Transition");
        o.end("t:Transitions");
        o.end(&format!("t:{tag}"));
        return;
    }
    let zone = Zone::resolve(id).or_else(|| rules.filter(|r| !r.rules.is_empty()).map(Zone::from_rules_matched)).unwrap_or_else(Zone::utc);
    let win = zone.windows_name().unwrap_or_else(|| id.to_owned());
    let mut def = to_ews_definition(&zone.to_rules(chrono::Utc::now().year()));
    def.id = win.clone();
    def.name = display_name(&win);
    o.start(&format!("t:{tag}"), &[("Id", &def.id), ("Name", &def.name)]);
    o.start("t:Periods", &[]);
    for p in &def.periods {
        o.empty("t:Period", &[("Bias", &duration(p.bias_minutes)), ("Name", &p.name), ("Id", &p.id)]);
    }
    o.end("t:Periods");
    o.start("t:TransitionsGroups", &[]);
    for g in &def.groups {
        o.start("t:TransitionsGroup", &[("Id", &g.id)]);
        if g.transitions.is_empty() {
            // No daylight saving: the group only points at the standard period.
            o.start("t:Transition", &[]);
            target(o, "Period", def.periods.first().map_or("Std", |p| p.id.as_str()));
            o.end("t:Transition");
        }
        for t in &g.transitions {
            write_transition(o, t);
        }
        o.end("t:TransitionsGroup");
    }
    o.end("t:TransitionsGroups");
    o.start("t:Transitions", &[]);
    o.start("t:Transition", &[]);
    target(o, "Group", def.groups.first().map_or("0", |g| g.id.as_str()));
    o.end("t:Transition");
    o.end("t:Transitions");
    o.end(&format!("t:{tag}"));
}

fn parse_transition(n: &Node) -> Option<EwsTransition> {
    let to = n.t("To")?.trimmed().to_owned();
    let time_offset_minutes = parse_duration(n.t_text("TimeOffset").unwrap_or("PT0H")).unwrap_or(0);
    let month = || n.t_text("Month").and_then(|m| m.parse::<u8>().ok());
    let date = match n.name.as_str() {
        "RecurringDayTransition" => EwsTransitionDate::RecurringDay { month: month()?, weekday: Weekday::parse(n.t_text("DayOfWeek")?)?, occurrence: n.t_text("Occurrence")?.parse().ok()? },
        "RecurringDateTransition" => EwsTransitionDate::RecurringDate { month: month()?, day: n.t_text("Day")?.parse().ok()? },
        "AbsoluteDateTransition" => {
            let d = n.t_text("DateTime")?;
            EwsTransitionDate::Absolute { year: d.get(0..4)?.parse().ok()?, month: d.get(5..7)?.parse().ok()?, day: d.get(8..10)?.parse().ok()? }
        }
        _ => return None,
    };
    Some(EwsTransition { to, time_offset_minutes, date })
}

/// A zone the client sent: its id (a known name when `Id` is one, else the definition's id) and, for a
/// definition that carries periods, the rules (kept when no database zone matches).
pub fn parse_definition(n: &Node) -> Option<(String, Option<ZoneRules>)> {
    let id = n.attr("Id").unwrap_or_default().to_owned();
    let periods: Vec<EwsPeriod> = n
        .t("Periods")
        .map(|p| p.all(NS_T, "Period").filter_map(|p| Some(EwsPeriod { id: p.attr("Id")?.to_owned(), name: p.attr("Name").unwrap_or_default().to_owned(), bias_minutes: parse_duration(p.attr("Bias")?)? })).collect())
        .unwrap_or_default();
    // A bare Id (or an Id we know) is enough.
    if periods.is_empty() || Zone::resolve(&id).is_some() {
        return (!id.is_empty()).then_some((id, None));
    }
    let groups: Vec<EwsTransitionsGroup> = n
        .t("TransitionsGroups")
        .map(|gs| gs.all(NS_T, "TransitionsGroup").map(|g| EwsTransitionsGroup { id: g.attr("Id").unwrap_or_default().to_owned(), transitions: g.children.iter().filter_map(parse_transition).collect() }).collect())
        .unwrap_or_default();
    let def = EwsTimeZoneDefinition { id: id.clone(), name: n.attr("Name").unwrap_or_default().to_owned(), periods, groups };
    let rules = from_ews_definition(&def).ok()?;
    let zone = Zone::from_rules_matched(&rules);
    let name = zone.windows_name().filter(|_| zone.iana_name().is_some()).unwrap_or_else(|| if id.is_empty() { rules.name.clone() } else { id });
    Some((name, Some(rules)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(duration(-60), "-PT1H");
        assert_eq!(duration(0), "PT0H");
        assert_eq!(duration(330), "PT5H30M");
        assert_eq!(parse_duration("-PT1H"), Some(-60));
        assert_eq!(parse_duration("P0DT0H0M0.0S"), Some(0));
        assert_eq!(parse_duration("PT8H"), Some(480));
    }
}
