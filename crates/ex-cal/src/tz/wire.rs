//! Wire forms of time zones clients send, converted to and from the common [`ZoneRules`].
//!
//! * ActiveSync `TIME_ZONE_INFORMATION` (MS-ASDTYPE 2.7, 172 bytes, base64 in the protocol)
//! * MAPI `PidLidTimeZoneStruct` (MS-OXOCAL 2.2.1.? `TimeZoneStruct`, 48 bytes)
//! * MAPI `PidLidAppointmentTimeZoneDefinitionRecur` / `...StartDisplay` / `...EndDisplay`
//!   (MS-OXOCAL `TZDEFINITION` with `TZRULE` entries)
//! * EWS `TimeZoneDefinition` (periods, transition groups) and the legacy `MeetingTimeZone`
//!
//! iCalendar `VTIMEZONE` lives in [`crate::ical`].

use crate::error::{Error, Result};
use base64::Engine as _;
use ex_pim::{Weekday, ZoneRule, ZoneRules, ZoneTransition};

fn u16_at(b: &[u8], i: usize) -> Result<u16> {
    b.get(i..i + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or_else(|| Error::parse("truncated time zone structure"))
}
fn i32_at(b: &[u8], i: usize) -> Result<i32> {
    b.get(i..i + 4).map(|s| i32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or_else(|| Error::parse("truncated time zone structure"))
}

fn utf16_name(b: &[u8]) -> String {
    let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|u| *u != 0).collect();
    String::from_utf16_lossy(&units)
}

fn name_bytes(name: &str, units: usize) -> Vec<u8> {
    let mut out = vec![0u8; units * 2];
    for (i, u) in name.encode_utf16().take(units - 1).enumerate() {
        out[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
    }
    out
}

/// SYSTEMTIME (16 bytes) to a transition; `None` when the month is 0 (no transition). `year_override` is the
/// separate year field of `TimeZoneStruct`.
fn systemtime_to_transition(b: &[u8], year_override: Option<u16>) -> Result<Option<ZoneTransition>> {
    let year = year_override.filter(|y| *y != 0).unwrap_or(u16_at(b, 0)?);
    let month = u16_at(b, 2)?;
    let dow = u16_at(b, 4)?;
    let day = u16_at(b, 6)?;
    let (mut hour, minute, mut second, ms) = (u16_at(b, 8)?, u16_at(b, 10)?, u16_at(b, 12)?, u16_at(b, 14)?);
    if month == 0 {
        return Ok(None);
    }
    if !(1..=12).contains(&month) || dow > 6 || hour > 24 || minute > 59 || second > 59 {
        return Err(Error::parse("invalid SYSTEMTIME in time zone"));
    }
    let mut minute = minute;
    // 23:59:59.999 is how Windows writes "midnight at the end of the day".
    if hour == 23 && minute == 59 && second == 59 && ms >= 900 {
        hour = 24;
        minute = 0;
        second = 0;
    }
    let weekday = ex_pim::ALL_DAYS[dow as usize];
    let (week, year, day) = if year != 0 { (0, Some(i32::from(year)), Some(day.clamp(1, 31) as u8)) } else { (day.clamp(1, 5) as u8, None, None) };
    Ok(Some(ZoneTransition { month: month as u8, week, weekday, hour: hour as u8, minute: minute as u8, second: second as u8, year, day }))
}

fn transition_to_systemtime(t: Option<&ZoneTransition>) -> [u8; 16] {
    let mut b = [0u8; 16];
    let Some(t) = t else { return b };
    let (mut hour, mut minute, mut second, mut ms) = (u16::from(t.hour), u16::from(t.minute), u16::from(t.second), 0u16);
    if hour == 24 {
        hour = 23;
        minute = 59;
        second = 59;
        ms = 999;
    }
    let (year, day) = match (t.year, t.day) {
        (Some(y), Some(d)) => (y.clamp(0, 9999) as u16, u16::from(d)),
        _ => (0, u16::from(t.week.clamp(1, 5))),
    };
    for (i, v) in [year, u16::from(t.month), t.weekday as u16, day, hour, minute, second, ms].into_iter().enumerate() {
        b[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
    }
    b
}

fn single_rule(bias: i32, std_bias: i32, dst_bias: i32, std: Option<ZoneTransition>, dst: Option<ZoneTransition>) -> ZoneRule {
    // A zone without both transitions has no DST.
    let (std, dst) = if std.is_some() && dst.is_some() { (std, dst) } else { (None, None) };
    ZoneRule { from_year: 0, bias, standard_bias: std_bias, daylight_bias: if dst.is_some() { dst_bias } else { 0 }, standard_start: std, daylight_start: dst }
}

// ---------------------------------------------------------------------------------------- ActiveSync

/// Parses a `TIME_ZONE_INFORMATION` structure (172 bytes).
pub fn parse_tzi(b: &[u8]) -> Result<ZoneRules> {
    if b.len() != 172 {
        return Err(Error::parse(format!("TIME_ZONE_INFORMATION must be 172 bytes, got {}", b.len())));
    }
    let bias = i32_at(b, 0)?;
    let standard_name = utf16_name(&b[4..68]);
    let std = systemtime_to_transition(&b[68..84], None)?;
    let std_bias = i32_at(b, 84)?;
    let daylight_name = utf16_name(&b[88..152]);
    let dst = systemtime_to_transition(&b[152..168], None)?;
    let dst_bias = i32_at(b, 168)?;
    let name = if standard_name.is_empty() && bias == 0 && std.is_none() && dst.is_none() { "UTC".to_owned() } else { standard_name.clone() };
    Ok(ZoneRules { name, standard_name, daylight_name, rules: vec![single_rule(bias, std_bias, dst_bias, std, dst)] })
}

/// Decodes the base64 form used on the wire.
pub fn parse_tzi_base64(s: &str) -> Result<ZoneRules> {
    let raw = base64::engine::general_purpose::STANDARD.decode(s.trim()).map_err(|e| Error::parse(format!("bad base64 time zone: {e}")))?;
    parse_tzi(&raw)
}

/// Builds the 172-byte structure from the current (last) rule.
pub fn to_tzi(z: &ZoneRules) -> [u8; 172] {
    let mut out = Vec::with_capacity(172);
    let r = z.rules.last().cloned().unwrap_or_default();
    out.extend_from_slice(&r.bias.to_le_bytes());
    let std_name = if z.standard_name.is_empty() { &z.name } else { &z.standard_name };
    let dst_name = if z.daylight_name.is_empty() { &z.name } else { &z.daylight_name };
    out.extend_from_slice(&name_bytes(std_name, 32));
    out.extend_from_slice(&transition_to_systemtime(r.standard_start.as_ref()));
    out.extend_from_slice(&r.standard_bias.to_le_bytes());
    out.extend_from_slice(&name_bytes(dst_name, 32));
    out.extend_from_slice(&transition_to_systemtime(r.daylight_start.as_ref()));
    out.extend_from_slice(&r.daylight_bias.to_le_bytes());
    let mut a = [0u8; 172];
    a.copy_from_slice(&out);
    a
}

pub fn to_tzi_base64(z: &ZoneRules) -> String {
    base64::engine::general_purpose::STANDARD.encode(to_tzi(z))
}

// -------------------------------------------------------------------------------------------- MAPI

/// Parses `PidLidTimeZoneStruct` (48 bytes).
pub fn parse_timezone_struct(b: &[u8]) -> Result<ZoneRules> {
    if b.len() < 48 {
        return Err(Error::parse("PidLidTimeZoneStruct is 48 bytes"));
    }
    let bias = i32_at(b, 0)?;
    let std_bias = i32_at(b, 4)?;
    let dst_bias = i32_at(b, 8)?;
    let std_year = u16_at(b, 12)?;
    let std = systemtime_to_transition(&b[14..30], Some(std_year))?;
    let dst_year = u16_at(b, 30)?;
    let dst = systemtime_to_transition(&b[32..48], Some(dst_year))?;
    Ok(ZoneRules { rules: vec![single_rule(bias, std_bias, dst_bias, std, dst)], ..Default::default() })
}

pub fn to_timezone_struct(z: &ZoneRules) -> [u8; 48] {
    let r = z.rules.last().cloned().unwrap_or_default();
    let mut out = Vec::with_capacity(48);
    for v in [r.bias, r.standard_bias, r.daylight_bias] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for t in [r.standard_start.as_ref(), r.daylight_start.as_ref()] {
        let st = transition_to_systemtime(t);
        // wYear field first (0 for relative dates), then the SYSTEMTIME with wYear zeroed for relative ones.
        out.extend_from_slice(&u16::from_le_bytes([st[0], st[1]]).to_le_bytes());
        out.extend_from_slice(&st);
    }
    let mut a = [0u8; 48];
    a.copy_from_slice(&out);
    a
}

const TZRULE_FLAG_EFFECTIVE: u16 = 0x0002;
const TZDEF_FLAG_VALID_KEYNAME: u16 = 0x0002;

/// Parses a `TZDEFINITION` (`PidLidAppointmentTimeZoneDefinitionRecur`, `...StartDisplay`, `...EndDisplay`).
// Header = major 2, minor 1, cbHeader (6 + 2 * key length,
// counted after the first 4 bytes), flags, key length, UTF-16 key, rule count; then 66-byte rules.
pub fn parse_tz_definition(b: &[u8]) -> Result<ZoneRules> {
    if b.len() < 12 || b[0] < 2 {
        return Err(Error::parse("TZDEFINITION header"));
    }
    let _cb_header = u16_at(b, 2)?;
    let _flags = u16_at(b, 4)?;
    let cch = usize::from(u16_at(b, 6)?);
    if cch > 260 {
        return Err(Error::parse("TZDEFINITION key name too long"));
    }
    let key_end = 8 + cch * 2;
    let name = utf16_name(b.get(8..key_end).ok_or_else(|| Error::parse("TZDEFINITION key name"))?);
    let c_rules = usize::from(u16_at(b, key_end)?);
    if c_rules > 1024 {
        return Err(Error::parse("TZDEFINITION too many rules"));
    }
    let mut pos = key_end + 2;
    let mut rules = Vec::new();
    for _ in 0..c_rules {
        let r = b.get(pos..pos + 66).ok_or_else(|| Error::parse("TZRULE truncated"))?;
        let flags = u16_at(r, 4)?;
        let year = u16_at(r, 6)?;
        let bias = i32_at(r, 22)?;
        let std_bias = i32_at(r, 26)?;
        let dst_bias = i32_at(r, 30)?;
        let std = systemtime_to_transition(&r[34..50], None)?;
        let dst = systemtime_to_transition(&r[50..66], None)?;
        let mut rule = single_rule(bias, std_bias, dst_bias, std, dst);
        // Year 1 is how Exchange writes "from the beginning of time".
        rule.from_year = if year <= 1 { 0 } else { i32::from(year) };
        let _ = flags;
        rules.push(rule);
        pos += 66;
    }
    rules.sort_by_key(|r| r.from_year);
    Ok(ZoneRules { name: name.clone(), standard_name: name.clone(), daylight_name: name, rules })
}

/// Builds a `TZDEFINITION` with one `TZRULE` per rule.
pub fn to_tz_definition(z: &ZoneRules) -> Vec<u8> {
    let key: Vec<u16> = z.name.encode_utf16().take(260).collect();
    let mut out = vec![2u8, 1u8];
    let cb_header = (6 + key.len() * 2) as u16;
    out.extend_from_slice(&cb_header.to_le_bytes());
    out.extend_from_slice(&TZDEF_FLAG_VALID_KEYNAME.to_le_bytes());
    out.extend_from_slice(&(key.len() as u16).to_le_bytes());
    for u in &key {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.extend_from_slice(&(z.rules.len() as u16).to_le_bytes());
    for (i, r) in z.rules.iter().enumerate() {
        out.extend_from_slice(&[2, 1]);
        out.extend_from_slice(&62u16.to_le_bytes());
        let flags = if i + 1 == z.rules.len() { TZRULE_FLAG_EFFECTIVE } else { 0 };
        out.extend_from_slice(&flags.to_le_bytes());
        let year = if r.from_year <= 0 { 1 } else { r.from_year.clamp(1, 9999) as u16 };
        out.extend_from_slice(&year.to_le_bytes());
        // Month 1, day of week 0, day 1, then zero time fields (the rest of the SYSTEMTIME).
        out.extend_from_slice(&[1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        for v in [r.bias, r.standard_bias, r.daylight_bias] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&transition_to_systemtime(r.standard_start.as_ref()));
        out.extend_from_slice(&transition_to_systemtime(r.daylight_start.as_ref()));
    }
    out
}

// --------------------------------------------------------------------------------------------- EWS

/// How an EWS transition's date is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EwsTransitionDate {
    /// `RecurringDayTransition`: nth weekday of a month; `occurrence` 1..=4 or -1 for the last.
    RecurringDay { month: u8, weekday: Weekday, occurrence: i32 },
    /// `RecurringDateTransition`: month and day.
    RecurringDate { month: u8, day: u8 },
    /// `AbsoluteDateTransition`: one date.
    Absolute { year: i32, month: u8, day: u8 },
}

/// One transition of a `TransitionsGroup`: switch to the period `to` at `time_offset_minutes` after local midnight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EwsTransition {
    /// `Id` of the target period.
    pub to: String,
    pub time_offset_minutes: i32,
    pub date: EwsTransitionDate,
}

/// `Period`: `bias_minutes` is the full bias (`UTC = local + bias`), as EWS writes it (`PT8H` is 480).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EwsPeriod {
    pub id: String,
    pub name: String,
    pub bias_minutes: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EwsTransitionsGroup {
    pub id: String,
    pub transitions: Vec<EwsTransition>,
}

/// EWS `TimeZoneDefinition` without the XML. `Transitions` (which group applies from which date) is reduced to
/// the last group: the one for current dates.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EwsTimeZoneDefinition {
    pub id: String,
    pub name: String,
    pub periods: Vec<EwsPeriod>,
    pub groups: Vec<EwsTransitionsGroup>,
}

fn is_daylight_period(p: &EwsPeriod, std_bias: i32) -> bool {
    let n = format!("{} {}", p.id, p.name).to_ascii_lowercase();
    n.contains("dlt") || n.contains("daylight") || p.bias_minutes < std_bias
}

fn ews_to_transition(t: &EwsTransition) -> Option<ZoneTransition> {
    let (hour, minute) = ((t.time_offset_minutes / 60).clamp(0, 24) as u8, (t.time_offset_minutes % 60) as u8);
    match t.date {
        EwsTransitionDate::RecurringDay { month, weekday, occurrence } => {
            Some(ZoneTransition { month, week: if !(0..=4).contains(&occurrence) { 5 } else { occurrence.max(1) as u8 }, weekday, hour, minute, second: 0, year: None, day: None })
        }
        EwsTransitionDate::RecurringDate { month, day } => Some(ZoneTransition { month, week: 1, weekday: Weekday::Sunday, hour, minute, second: 0, year: Some(0), day: Some(day) }),
        EwsTransitionDate::Absolute { year, month, day } => Some(ZoneTransition { month, week: 1, weekday: Weekday::Sunday, hour, minute, second: 0, year: Some(year), day: Some(day) }),
    }
}

/// Converts an EWS definition (current rules) to the common form. A definition with a single period or a group
/// without a daylight transition has no DST.
pub fn from_ews_definition(d: &EwsTimeZoneDefinition) -> Result<ZoneRules> {
    let std_period = d.periods.iter().max_by_key(|p| p.bias_minutes).or(d.periods.first()).ok_or_else(|| Error::parse("TimeZoneDefinition without periods"))?;
    // The standard period is the one with the largest bias (furthest west); EWS names it "Standard".
    let std_period = d.periods.iter().find(|p| p.name.eq_ignore_ascii_case("standard") || p.id.to_ascii_lowercase().starts_with("std")).unwrap_or(std_period);
    let std_bias = std_period.bias_minutes;
    let group = d.groups.last();
    let mut std_t = None;
    let mut dst_t = None;
    let mut dst_bias = 0;
    if let Some(g) = group {
        for t in &g.transitions {
            let Some(p) = d.periods.iter().find(|p| p.id == t.to) else { continue };
            if is_daylight_period(p, std_bias) {
                dst_t = ews_to_transition(t);
                dst_bias = p.bias_minutes - std_bias;
            } else {
                std_t = ews_to_transition(t);
            }
        }
    }
    let name = if d.id.is_empty() { d.name.clone() } else { d.id.clone() };
    Ok(ZoneRules { name, standard_name: d.name.clone(), daylight_name: d.name.clone(), rules: vec![single_rule(std_bias, 0, dst_bias, std_t, dst_t)] })
}

/// Builds an EWS definition: periods `Std` and (with DST) `Dlt/1`, one transitions group.
pub fn to_ews_definition(z: &ZoneRules) -> EwsTimeZoneDefinition {
    let r = z.rules.last().cloned().unwrap_or_default();
    let mut periods = vec![EwsPeriod { id: "Std".into(), name: "Standard".into(), bias_minutes: r.bias + r.standard_bias }];
    let mut transitions = vec![];
    if let (Some(s), Some(d)) = (&r.standard_start, &r.daylight_start) {
        periods.push(EwsPeriod { id: "Dlt/1".into(), name: "Daylight".into(), bias_minutes: r.bias + r.daylight_bias });
        let conv = |t: &ZoneTransition, to: &str| EwsTransition {
            to: to.into(),
            time_offset_minutes: i32::from(t.hour) * 60 + i32::from(t.minute),
            date: match (t.year, t.day) {
                (Some(y), Some(day)) if y != 0 => EwsTransitionDate::Absolute { year: y, month: t.month, day },
                (Some(_), Some(day)) => EwsTransitionDate::RecurringDate { month: t.month, day },
                _ => EwsTransitionDate::RecurringDay { month: t.month, weekday: t.weekday, occurrence: if t.week >= 5 { -1 } else { i32::from(t.week) } },
            },
        };
        transitions.push(conv(d, "Dlt/1"));
        transitions.push(conv(s, "Std"));
    }
    EwsTimeZoneDefinition { id: z.name.clone(), name: if z.standard_name.is_empty() { z.name.clone() } else { z.standard_name.clone() }, periods, groups: vec![EwsTransitionsGroup { id: "0".into(), transitions }] }
}

/// One half (`Standard` or `Daylight`) of the legacy EWS `MeetingTimeZone`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyPeriod {
    /// `Offset`: relative to `BaseOffset`, in minutes (0 for standard, -60 for DST).
    pub offset_minutes: i32,
    pub month: u8,
    /// `DayOfWeekIndex`: 1..=4, 5 for `Last`.
    pub week: u8,
    pub weekday: Weekday,
    pub hour: u8,
    pub minute: u8,
}

/// EWS `MeetingTimeZone` (the form older clients send in `CreateItem`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LegacyMeetingTimeZone {
    pub name: String,
    /// `BaseOffset` in minutes (`UTC = local + base`).
    pub base_offset_minutes: i32,
    pub standard: Option<LegacyPeriod>,
    pub daylight: Option<LegacyPeriod>,
}

pub fn from_legacy_meeting_time_zone(z: &LegacyMeetingTimeZone) -> ZoneRules {
    let conv = |p: &LegacyPeriod| ZoneTransition { month: p.month, week: p.week.clamp(1, 5), weekday: p.weekday, hour: p.hour, minute: p.minute, second: 0, year: None, day: None };
    let std = z.standard.as_ref();
    let dst = z.daylight.as_ref();
    let rule = single_rule(z.base_offset_minutes, std.map_or(0, |p| p.offset_minutes), dst.map_or(0, |p| p.offset_minutes), std.map(conv), dst.map(conv));
    ZoneRules { name: z.name.clone(), standard_name: z.name.clone(), daylight_name: z.name.clone(), rules: vec![rule] }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Zone;
    use chrono::{TimeZone as _, Utc};

    fn berlin_rules() -> ZoneRules {
        Zone::iana("Europe/Berlin").unwrap().to_rules(2026)
    }

    #[test]
    fn tzi_round_trip_and_known_blob() {
        let z = berlin_rules();
        let b = to_tzi(&z);
        assert_eq!(b.len(), 172);
        assert_eq!(i32::from_le_bytes(b[0..4].try_into().unwrap()), -60);
        let back = parse_tzi(&b).unwrap();
        assert_eq!(back.rules, z.rules);
        assert_eq!(back.standard_name, "W. Europe Standard Time");
        assert_eq!(super::super::match_rules(&back).as_deref(), Some("Europe/Berlin"));
        let b64 = to_tzi_base64(&z);
        assert_eq!(parse_tzi_base64(&b64).unwrap().rules, z.rules);
        // All-zero blob is UTC.
        let utc = parse_tzi(&[0u8; 172]).unwrap();
        assert_eq!(utc.name, "UTC");
        assert!(utc.rules[0].daylight_start.is_none());
        assert!(parse_tzi(&[0u8; 10]).is_err());
        assert!(parse_tzi_base64("!!!").is_err());
    }

    #[test]
    fn tzi_midnight_end_of_day_transition() {
        // Windows writes 23:59:59.999 for transitions at 24:00.
        let t = ZoneTransition { month: 3, week: 5, weekday: Weekday::Saturday, hour: 24, minute: 0, second: 0, year: None, day: None };
        let st = transition_to_systemtime(Some(&t));
        assert_eq!(u16::from_le_bytes([st[8], st[9]]), 23);
        assert_eq!(u16::from_le_bytes([st[14], st[15]]), 999);
        assert_eq!(systemtime_to_transition(&st, None).unwrap().unwrap(), t);
    }

    #[test]
    fn mapi_structs_round_trip() {
        let z = Zone::iana("America/New_York").unwrap().to_rules(2026);
        let s = to_timezone_struct(&z);
        let back = parse_timezone_struct(&s).unwrap();
        assert_eq!(back.rules[0].bias, 300);
        assert_eq!(back.rules[0].daylight_start, z.rules[0].daylight_start);
        assert_eq!(back.rules[0].standard_start, z.rules[0].standard_start);
        assert!(parse_timezone_struct(&[0; 10]).is_err());

        let mut z2 = z.clone();
        z2.rules[0].from_year = 0;
        z2.rules.push(ZoneRule { from_year: 2030, ..z.rules[0].clone() });
        let d = to_tz_definition(&z2);
        assert_eq!(&d[..2], &[2, 1]);
        // Exchange layout: header size = 6 + 2 * key length, header flags 2, key length, key, rule count.
        let klen = "Eastern Standard Time".len();
        assert_eq!(u16::from_le_bytes([d[2], d[3]]) as usize, 6 + 2 * klen);
        assert_eq!(u16::from_le_bytes([d[4], d[5]]), 2);
        assert_eq!(u16::from_le_bytes([d[6], d[7]]) as usize, klen);
        let r0 = 8 + 2 * klen + 2;
        assert_eq!(&d[r0..r0 + 4], &[2, 1, 62, 0]);
        // First rule: not effective, year 1, month 1, day 1; last rule: effective flag 2 only.
        assert_eq!(u16::from_le_bytes([d[r0 + 4], d[r0 + 5]]), 0);
        assert_eq!(u16::from_le_bytes([d[r0 + 6], d[r0 + 7]]), 1);
        assert_eq!((d[r0 + 8], d[r0 + 12]), (1, 1));
        assert_eq!(u16::from_le_bytes([d[r0 + 66 + 4], d[r0 + 66 + 5]]), 2);
        assert_eq!(u16::from_le_bytes([d[r0 + 66 + 6], d[r0 + 66 + 7]]), 2030);
        let back = parse_tz_definition(&d).unwrap();
        assert_eq!(back.name, "Eastern Standard Time");
        assert_eq!(back.rules.len(), 2);
        assert_eq!(back.rules[1].from_year, 2030);
        assert_eq!(back.rules[0].daylight_start, z.rules[0].daylight_start);
        assert!(parse_tz_definition(&d[..20]).is_err());
        assert!(parse_tz_definition(&[]).is_err());
        let zone = Zone::from_rules(&back);
        assert_eq!(zone.offset_at(Utc.with_ymd_and_hms(2026, 7, 1, 12, 0, 0).unwrap()), -4 * 3600);
    }

    #[test]
    fn ews_definition_round_trip() {
        let z = berlin_rules();
        let d = to_ews_definition(&z);
        assert_eq!(d.periods.len(), 2);
        assert_eq!(d.periods[0].bias_minutes, -60);
        assert_eq!(d.periods[1].bias_minutes, -120);
        let back = from_ews_definition(&d).unwrap();
        assert_eq!(back.rules[0], z.rules[0]);
        // No-DST zone.
        let tokyo = to_ews_definition(&Zone::iana("Asia/Tokyo").unwrap().to_rules(2026));
        assert_eq!(tokyo.periods.len(), 1);
        let r = from_ews_definition(&tokyo).unwrap();
        assert!(r.rules[0].daylight_start.is_none());
        assert_eq!(r.rules[0].bias, -540);
        assert!(from_ews_definition(&EwsTimeZoneDefinition::default()).is_err());
    }

    #[test]
    fn legacy_meeting_time_zone() {
        let l = LegacyMeetingTimeZone {
            name: "Customized Time Zone".into(),
            base_offset_minutes: 480,
            standard: Some(LegacyPeriod { offset_minutes: 0, month: 11, week: 1, weekday: Weekday::Sunday, hour: 2, minute: 0 }),
            daylight: Some(LegacyPeriod { offset_minutes: -60, month: 3, week: 2, weekday: Weekday::Sunday, hour: 2, minute: 0 }),
        };
        let r = from_legacy_meeting_time_zone(&l);
        assert_eq!(super::super::match_rules(&r).as_deref(), Some("America/Los_Angeles"));
    }
}
