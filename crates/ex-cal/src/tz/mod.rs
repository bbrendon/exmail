//! Time zones for calendar work.
//!
//! [`Zone`] is the one time-zone type the rest of the library uses. It is built from
//!
//! * an IANA name (`Europe/Berlin`, embedded tz database),
//! * a Windows name (`W. Europe Standard Time`, CLDR `windowsZones` mapping, see [`windows`]),
//! * a rule-based definition ([`ex_pim::ZoneRules`]) as clients send them: ActiveSync `TIME_ZONE_INFORMATION`,
//!   MAPI `PidLidTimeZoneStruct` / `PidLidAppointmentTimeZoneDefinitionRecur`, EWS `TimeZoneDefinition`,
//!   iCalendar `VTIMEZONE` (see [`wire`]),
//!
//! and answers the questions recurrence needs: UTC offset at an instant, UTC to local, local to UTC (with the
//! Outlook / RFC 5545 rule for DST gaps and overlaps), and the transitions in a range.
//! [`match_rules`] finds the IANA zone a rule-based definition describes.

mod matcher;
pub mod registry;
mod registry_data;
pub mod rules;
pub mod windows;
pub mod wire;

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone as _, Timelike, Utc};
use ex_pim::{CalendarItem, ZoneRules};
use std::sync::Arc;

pub use matcher::match_rules;

/// What happens to a local wall-clock time in a zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalTime {
    /// Exactly one instant.
    Single(DateTime<Utc>),
    /// The clock showed this time twice (DST ends): first (daylight) and second (standard) instant.
    Overlap(DateTime<Utc>, DateTime<Utc>),
    /// The clock skipped this time (DST starts): the instants obtained with the offset before and after the gap.
    Gap { before: DateTime<Utc>, after: DateTime<Utc> },
}

impl LocalTime {
    /// The instant Outlook and RFC 5545 use: the first one of an overlap, and for a time in a gap the instant
    /// computed with the offset from before the gap (so 02:30 becomes 03:30).
    pub fn compatible(self) -> DateTime<Utc> {
        match self {
            LocalTime::Single(t) | LocalTime::Overlap(t, _) => t,
            LocalTime::Gap { before, .. } => before,
        }
    }
}

/// A zone transition (offset change).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    pub at: DateTime<Utc>,
    /// UTC offset (seconds east of UTC) before and after.
    pub offset_before: i32,
    pub offset_after: i32,
    /// Daylight saving time in effect after the transition.
    pub dst_after: bool,
}

#[derive(Clone)]
enum Repr {
    Utc,
    Iana { name: String, tz: jiff::tz::TimeZone },
    Rules(Arc<rules::RuleZone>),
}

/// A time zone.
#[derive(Clone)]
pub struct Zone {
    repr: Repr,
}

impl std::fmt::Debug for Zone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Zone({})", self.name())
    }
}

impl PartialEq for Zone {
    fn eq(&self, other: &Self) -> bool {
        match (&self.repr, &other.repr) {
            (Repr::Utc, Repr::Utc) => true,
            (Repr::Iana { name: a, .. }, Repr::Iana { name: b, .. }) => a == b,
            (Repr::Rules(a), Repr::Rules(b)) => a.rules == b.rules,
            _ => false,
        }
    }
}

fn jiff_ts(t: DateTime<Utc>) -> jiff::Timestamp {
    jiff::Timestamp::from_second(t.timestamp()).unwrap_or(jiff::Timestamp::UNIX_EPOCH)
}

fn from_ts(s: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(s, 0).unwrap_or_default()
}

fn civil_of(n: NaiveDateTime) -> Option<jiff::civil::DateTime> {
    jiff::civil::DateTime::new(i16::try_from(n.year()).ok()?, n.month() as i8, n.day() as i8, n.hour() as i8, n.minute() as i8, n.second() as i8, 0).ok()
}

impl Zone {
    pub fn utc() -> Zone {
        Zone { repr: Repr::Utc }
    }

    /// Looks up an IANA name in the embedded database (case-insensitive).
    pub fn iana(name: &str) -> Option<Zone> {
        let name = name.trim();
        if name.eq_ignore_ascii_case("utc") || name.eq_ignore_ascii_case("etc/utc") || name.eq_ignore_ascii_case("z") {
            return Some(Zone::utc());
        }
        if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_+-".contains(&b)) {
            return None;
        }
        let name = windows::current_iana(name);
        let tz = jiff::tz::TimeZone::get(name).ok()?;
        let canonical = tz.iana_name().unwrap_or(name).to_owned();
        Some(Zone { repr: Repr::Iana { name: canonical, tz } })
    }

    /// Resolves any zone id clients use: IANA name, Windows name, `UTC`/`GMT`, and IANA names carrying a
    /// vendor prefix (`/mozilla.org/20070129_1/Europe/Berlin`, `/softwarestudio.org/Olson_20011030_5/Europe/Berlin`).
    pub fn resolve(id: &str) -> Option<Zone> {
        let id = id.trim().trim_matches('"');
        if id.is_empty() {
            return None;
        }
        if id.eq_ignore_ascii_case("gmt") || id.eq_ignore_ascii_case("utc") || id.eq_ignore_ascii_case("z") || id.eq_ignore_ascii_case("coordinated universal time") {
            return Some(Zone::utc());
        }
        // Windows names first: some (`UTC`, `Central Standard Time`) are also accepted as IANA names by some databases.
        if let Some(iana) = windows::windows_to_iana(id) {
            return Zone::iana(iana);
        }
        if let Some(z) = Zone::iana(id) {
            return Some(z);
        }
        if id.starts_with('/') {
            // Vendor prefix: try every suffix that starts after a '/'.
            let mut rest = id;
            while let Some(i) = rest[1..].find('/') {
                rest = &rest[i + 1..];
                if let Some(z) = Zone::iana(&rest[1..]) {
                    return Some(z);
                }
            }
        }
        None
    }

    /// A rule-based zone (not matched against the IANA database; use [`match_rules`] / [`Zone::from_rules_matched`]).
    pub fn from_rules(r: &ZoneRules) -> Zone {
        Zone { repr: Repr::Rules(Arc::new(rules::RuleZone::new(r))) }
    }

    /// The IANA zone equal to `r` over 2015-2040 when there is one, otherwise the rule-based zone.
    pub fn from_rules_matched(r: &ZoneRules) -> Zone {
        match_rules(r).and_then(|n| Zone::iana(&n)).unwrap_or_else(|| Zone::from_rules(r))
    }

    /// The zone of a calendar item: `timezone` by name, else its `time_zone_rules`, else UTC.
    pub fn for_item(c: &CalendarItem) -> Zone {
        Self::try_for_item(c).unwrap_or_else(Zone::utc)
    }

    /// Like [`Zone::for_item`] but `None` when the item names no zone at all.
    pub fn try_for_item(c: &CalendarItem) -> Option<Zone> {
        if let Some(z) = c.timezone.as_deref().and_then(Zone::resolve) {
            return Some(z);
        }
        c.time_zone_rules.as_ref().filter(|r| !r.rules.is_empty()).map(Zone::from_rules_matched)
    }

    /// Zone of the end time of an item (`end_timezone`, else the start zone).
    pub fn end_for_item(c: &CalendarItem) -> Zone {
        c.end_timezone.as_deref().and_then(Zone::resolve).unwrap_or_else(|| Zone::for_item(c))
    }

    pub fn is_utc(&self) -> bool {
        matches!(self.repr, Repr::Utc) || self.iana_name() == Some("Etc/UTC")
    }

    /// Display / storage name: IANA name, `UTC`, or the id of the rule definition.
    pub fn name(&self) -> String {
        match &self.repr {
            Repr::Utc => "UTC".into(),
            Repr::Iana { name, .. } => name.clone(),
            Repr::Rules(r) => r.name.clone(),
        }
    }

    pub fn iana_name(&self) -> Option<&str> {
        match &self.repr {
            Repr::Utc => Some("UTC"),
            Repr::Iana { name, .. } => Some(name),
            Repr::Rules(_) => None,
        }
    }

    /// Windows name for the zone (CLDR mapping), or the rule id when it already is one.
    pub fn windows_name(&self) -> Option<String> {
        match &self.repr {
            Repr::Utc => Some("UTC".into()),
            Repr::Iana { name, .. } => windows::iana_to_windows(name).map(str::to_owned),
            Repr::Rules(r) => (!r.name.is_empty()).then(|| r.name.clone()),
        }
    }

    /// The rules of the zone in the common representation, for sending them to clients (current rules for
    /// IANA zones, derived from the transitions around `year`).
    pub fn to_rules(&self, year: i32) -> ZoneRules {
        match &self.repr {
            Repr::Rules(r) => r.source.clone(),
            _ => rules::rules_from_zone(self, year),
        }
    }

    /// The rule definition of a rule-based zone (`None` for IANA and UTC zones).
    pub fn rules(&self) -> Option<&ZoneRules> {
        match &self.repr {
            Repr::Rules(r) => Some(&r.source),
            _ => None,
        }
    }

    /// UTC offset in seconds east of UTC at `t`.
    pub fn offset_at(&self, t: DateTime<Utc>) -> i32 {
        match &self.repr {
            Repr::Utc => 0,
            Repr::Iana { tz, .. } => tz.to_offset(jiff_ts(t)).seconds(),
            Repr::Rules(r) => r.offset_at(t).0,
        }
    }

    /// Whether daylight saving time is in effect at `t`.
    pub fn is_dst_at(&self, t: DateTime<Utc>) -> bool {
        match &self.repr {
            Repr::Utc => false,
            Repr::Iana { tz, .. } => matches!(tz.to_offset_info(jiff_ts(t)).dst(), jiff::tz::Dst::Yes),
            Repr::Rules(r) => r.offset_at(t).1,
        }
    }

    /// Local wall-clock time at `t`.
    pub fn to_local(&self, t: DateTime<Utc>) -> NaiveDateTime {
        t.naive_utc() + Duration::seconds(i64::from(self.offset_at(t)))
    }

    /// All instants a local wall-clock time maps to.
    pub fn map_local(&self, n: NaiveDateTime) -> LocalTime {
        let utc_of = |off: i32| Utc.from_utc_datetime(&(n - Duration::seconds(i64::from(off))));
        match &self.repr {
            Repr::Utc => LocalTime::Single(Utc.from_utc_datetime(&n)),
            Repr::Iana { tz, .. } => {
                let Some(civil) = civil_of(n) else { return LocalTime::Single(Utc.from_utc_datetime(&n)) };
                match tz.to_ambiguous_timestamp(civil).offset() {
                    jiff::tz::AmbiguousOffset::Unambiguous { offset } => LocalTime::Single(utc_of(offset.seconds())),
                    jiff::tz::AmbiguousOffset::Gap { before, after } => LocalTime::Gap { before: utc_of(before.seconds()), after: utc_of(after.seconds()) },
                    jiff::tz::AmbiguousOffset::Fold { before, after } => LocalTime::Overlap(utc_of(before.seconds()), utc_of(after.seconds())),
                }
            }
            Repr::Rules(r) => {
                // Try both offsets of the year around `n`.
                let (std, dst) = r.offsets_near(n);
                let ok = |off: i32| {
                    let u = utc_of(off);
                    r.offset_at(u).0 == off
                };
                match (ok(std), ok(dst), std == dst) {
                    (_, _, true) => LocalTime::Single(utc_of(std)),
                    (true, true, _) => {
                        let (a, b) = (utc_of(dst.max(std)), utc_of(dst.min(std)));
                        LocalTime::Overlap(a, b)
                    }
                    (true, false, _) => LocalTime::Single(utc_of(std)),
                    (false, true, _) => LocalTime::Single(utc_of(dst)),
                    (false, false, _) => {
                        // Gap: offset before the transition is the smaller one when clocks go forward.
                        let (lo, hi) = (std.min(dst), std.max(dst));
                        LocalTime::Gap { before: utc_of(lo), after: utc_of(hi) }
                    }
                }
            }
        }
    }

    /// Local wall-clock time to UTC with the "compatible" rule (see [`LocalTime::compatible`]).
    pub fn local_to_utc(&self, n: NaiveDateTime) -> DateTime<Utc> {
        self.map_local(n).compatible()
    }

    /// Offset changes in `[from, to)`, in order.
    pub fn transitions(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<Transition> {
        match &self.repr {
            Repr::Utc => vec![],
            Repr::Iana { tz, .. } => {
                let mut out = vec![];
                let mut prev = self.offset_at(from);
                for t in tz.following(jiff_ts(from - Duration::seconds(1))) {
                    let at = from_ts(t.timestamp().as_second());
                    if at >= to {
                        break;
                    }
                    if at < from {
                        continue;
                    }
                    let after = t.offset().seconds();
                    out.push(Transition { at, offset_before: prev, offset_after: after, dst_after: matches!(t.dst(), jiff::tz::Dst::Yes) });
                    prev = after;
                }
                out
            }
            Repr::Rules(r) => r.transitions(from, to),
        }
    }
}

/// Helpers on dates used throughout the crate.
pub(crate) fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.pred_opt())
        .map_or(30, |d| d.day())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
    }
    fn local(y: i32, m: u32, d: u32, h: u32, mi: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(h, mi, 0).unwrap()
    }

    #[test]
    fn resolves_names() {
        assert_eq!(Zone::resolve("Europe/Berlin").unwrap().name(), "Europe/Berlin");
        assert_eq!(Zone::resolve("W. Europe Standard Time").unwrap().name(), "Europe/Berlin");
        assert_eq!(Zone::resolve("Pacific Standard Time").unwrap().name(), "America/Los_Angeles");
        assert_eq!(Zone::resolve("/mozilla.org/20070129_1/Europe/Paris").unwrap().name(), "Europe/Paris");
        assert_eq!(Zone::resolve("/softwarestudio.org/Olson_20011030_5/America/New_York").unwrap().name(), "America/New_York");
        assert!(Zone::resolve("GMT").unwrap().is_utc());
        assert_eq!(Zone::resolve("Asia/Calcutta").unwrap().name(), "Asia/Kolkata");
        assert_eq!(Zone::resolve("India Standard Time").unwrap().name(), "Asia/Kolkata");
        assert_eq!(Zone::resolve("US/Pacific").unwrap().offset_at(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()), -8 * 3600);
        assert_eq!(Zone::resolve("Asia/Kolkata").unwrap().windows_name().as_deref(), Some("India Standard Time"));
        assert!(Zone::resolve("Nowhere/Land").is_none());
        assert!(Zone::resolve("").is_none());
        assert!(Zone::resolve("../../etc/passwd").is_none());
        assert_eq!(Zone::resolve("europe/berlin").unwrap().name(), "Europe/Berlin");
        assert_eq!(Zone::resolve("Europe/Berlin").unwrap().windows_name().as_deref(), Some("W. Europe Standard Time"));
    }

    #[test]
    fn offsets_and_dst_us_eu_south() {
        let ny = Zone::iana("America/New_York").unwrap();
        assert_eq!(ny.offset_at(utc(2026, 1, 15, 12, 0)), -5 * 3600);
        assert_eq!(ny.offset_at(utc(2026, 7, 15, 12, 0)), -4 * 3600);
        assert!(ny.is_dst_at(utc(2026, 7, 15, 12, 0)));
        let be = Zone::iana("Europe/Berlin").unwrap();
        assert_eq!(be.offset_at(utc(2026, 3, 29, 0, 59)), 3600);
        assert_eq!(be.offset_at(utc(2026, 3, 29, 1, 0)), 7200);
        let syd = Zone::iana("Australia/Sydney").unwrap();
        assert_eq!(syd.offset_at(utc(2026, 1, 15, 0, 0)), 11 * 3600);
        assert_eq!(syd.offset_at(utc(2026, 7, 15, 0, 0)), 10 * 3600);
    }

    #[test]
    fn gaps_and_overlaps_follow_outlook_rules() {
        let ny = Zone::iana("America/New_York").unwrap();
        // 2026-03-08 02:30 does not exist: becomes 03:30 EDT = 07:30Z.
        assert_eq!(ny.local_to_utc(local(2026, 3, 8, 2, 30)), utc(2026, 3, 8, 7, 30));
        assert!(matches!(ny.map_local(local(2026, 3, 8, 2, 30)), LocalTime::Gap { .. }));
        // 2026-11-01 01:30 happens twice: the first (EDT) is used.
        assert_eq!(ny.local_to_utc(local(2026, 11, 1, 1, 30)), utc(2026, 11, 1, 5, 30));
        match ny.map_local(local(2026, 11, 1, 1, 30)) {
            LocalTime::Overlap(a, b) => {
                assert_eq!(a, utc(2026, 11, 1, 5, 30));
                assert_eq!(b, utc(2026, 11, 1, 6, 30));
            }
            o => panic!("{o:?}"),
        }
        let be = Zone::iana("Europe/Berlin").unwrap();
        assert_eq!(be.local_to_utc(local(2026, 3, 29, 2, 30)), utc(2026, 3, 29, 1, 30));
        assert_eq!(be.local_to_utc(local(2026, 10, 25, 2, 30)), utc(2026, 10, 25, 0, 30));
        // Southern hemisphere: Sydney DST ends first Sunday of April (03:00 -> 02:00), starts first Sunday of October.
        let syd = Zone::iana("Australia/Sydney").unwrap();
        assert_eq!(syd.local_to_utc(local(2026, 4, 5, 2, 30)), utc(2026, 4, 4, 15, 30));
        assert_eq!(syd.local_to_utc(local(2026, 10, 4, 2, 30)), utc(2026, 10, 3, 16, 30));
    }

    #[test]
    fn transitions_listed() {
        let be = Zone::iana("Europe/Berlin").unwrap();
        let t = be.transitions(utc(2026, 1, 1, 0, 0), utc(2027, 1, 1, 0, 0));
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].at, utc(2026, 3, 29, 1, 0));
        assert_eq!((t[0].offset_before, t[0].offset_after, t[0].dst_after), (3600, 7200, true));
        assert_eq!(t[1].at, utc(2026, 10, 25, 1, 0));
        assert!(!t[1].dst_after);
        assert!(Zone::utc().transitions(utc(2026, 1, 1, 0, 0), utc(2027, 1, 1, 0, 0)).is_empty());
        let tokyo = Zone::iana("Asia/Tokyo").unwrap();
        assert!(tokyo.transitions(utc(2026, 1, 1, 0, 0), utc(2027, 1, 1, 0, 0)).is_empty());
    }

    #[test]
    fn days_in_month_works() {
        assert_eq!(days_in_month(2028, 2), 29);
        assert_eq!(days_in_month(2027, 2), 28);
        assert_eq!(days_in_month(2026, 12), 31);
    }
}
