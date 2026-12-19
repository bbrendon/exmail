use super::*;
use chrono::{NaiveDate, TimeZone as _};


use super::lab_vectors::*;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn utc(s: &str) -> DateTime<Utc> {
    Utc.from_utc_datetime(&NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").unwrap())
}

fn zone() -> Zone {
    Zone::resolve("W. Europe Standard Time").unwrap()
}

fn item_of(v: &Vector) -> CalendarItem {
    CalendarItem {
        subject: format!("mrc {}", v.name),
        location: "room one".into(),
        start: Some(utc(v.start)),
        end: Some(utc(v.end)),
        all_day: v.all_day,
        reminder_minutes: Some(15),
        timezone: Some("W. Europe Standard Time".into()),
        ..Default::default()
    }
}

#[test]
fn lab_blobs_are_written_back_byte_for_byte() {
    for v in VECTORS {
        let raw = hex(v.blob);
        let b = Blob::parse(&raw).unwrap_or_else(|e| panic!("{}: {e}", v.name));
        assert_eq!(b.to_bytes(), raw, "{}: parse then write", v.name);
    }
}

#[test]
fn lab_blobs_survive_the_model() {
    for v in VECTORS {
        let raw = hex(v.blob);
        let b = Blob::parse(&raw).unwrap();
        let mut item = item_of(v);
        b.apply_to_item(&mut item, &zone()).unwrap_or_else(|e| panic!("{}: {e}", v.name));
        assert!(item.recurrence.is_some(), "{}", v.name);
        let again = Blob::from_item(&item, &zone()).unwrap_or_else(|e| panic!("{}: {e}", v.name));
        assert_eq!(again.to_bytes(), raw, "{}: model then blob", v.name);
        let mut expected = b.clone();
        if expected.range == Range::NoEnd {
            expected.end_date = again.end_date;
        }
        assert_eq!(again, expected, "{}", v.name);
    }
}

#[test]
fn derived_properties_match_the_lab() {
    let z = zone();
    let now = NaiveDate::from_ymd_opt(2026, 12, 5).unwrap().and_hms_opt(12, 0, 0).unwrap();
    for v in VECTORS {
        let b = Blob::parse(&hex(v.blob)).unwrap();
        let d = b.derived();
        assert_eq!(d.recurrence_type, v.recurrence_type, "{}", v.name);
        assert_eq!(z.local_to_utc(d.clip_start), utc(v.clip_start), "{} clip start", v.name);
        assert_eq!(z.local_to_utc(d.clip_end), utc(v.clip_end), "{} clip end", v.name);
        assert_eq!(b.when(now), v.text, "{}", v.name);
    }
}

#[test]
fn time_zone_properties_match_the_lab() {
    let z = zone();
    let rules = z.to_rules(2026);
    assert_eq!(crate::tz::wire::to_timezone_struct(&rules).to_vec(), hex(TZ_STRUCT));
    assert_eq!(crate::tz::wire::to_tz_definition(&rules), hex(TZ_DEFINITION));
}

#[test]
fn invalid_blobs_are_refused() {
    let good = hex(VECTORS.iter().find(|v| v.name == "daily").unwrap().blob);
    // every truncation must fail or parse without panicking
    for n in 0..good.len() {
        let _ = Blob::parse(&good[..n]);
    }
    assert!(Blob::parse(&[]).is_err());
    // unknown recurrence type
    let mut b = good.clone();
    b[6] = 9;
    assert!(Blob::parse(&b).is_err());
    // unsupported calendar type
    let mut b = good.clone();
    b[8] = 99;
    assert!(Blob::parse(&b).is_err());
    // an interval over 1000 days
    let mut b = good.clone();
    b[14..18].copy_from_slice(&(1441i32 * 1001).to_le_bytes());
    assert!(Blob::parse(&b).is_err());
    // a period that is not a whole number of days
    let mut b = good.clone();
    b[14..18].copy_from_slice(&1441i32.to_le_bytes());
    assert!(Blob::parse(&b).is_err());
}

#[test]
fn zero_occurrences_mean_no_end() {
    let v = VECTORS.iter().find(|v| v.name == "daily").unwrap();
    let mut raw = hex(v.blob);
    // OccurrenceCount at offset 14 + 4 + 4 + 4 (end type) = 26
    raw[26..30].copy_from_slice(&0i32.to_le_bytes());
    let b = Blob::parse(&raw).unwrap();
    assert_eq!(b.range, Range::NoEnd);
    assert!(b.anomalies.zero_occurrences_is_no_end);
}

#[test]
fn exception_with_wide_strings() {
    let v = VECTORS.iter().find(|v| v.name == "exceptions").unwrap();
    let b = Blob::parse(&hex(v.blob)).unwrap();
    assert_eq!(b.exceptions.len(), 1);
    assert_eq!(b.deleted.len(), 1);
    let e = &b.exceptions[0];
    assert_eq!(e.subject.as_deref(), Some("mrc exceptions changed"));
    assert_eq!(e.location.as_deref(), Some("room two"));
    assert_eq!(e.busy_status, Some(1));
    let mut item = item_of(v);
    b.apply_to_item(&mut item, &zone()).unwrap();
    assert_eq!(item.exceptions.len(), 1);
    assert_eq!(item.deleted_occurrences.len(), 1);
    assert_eq!(item.exceptions[0].subject, "mrc exceptions changed");
    assert_eq!(item.exceptions[0].busy, BusyStatus::Tentative);
    assert_eq!(item.exceptions[0].start, Some(utc("2026-12-31T12:00:00")));
    assert_eq!(item.exceptions[0].original_start, Some(utc("2026-12-31T08:00:00")));
}

#[test]
fn exceptions_outside_the_pattern_are_dropped() {
    let v = VECTORS.iter().find(|v| v.name == "exceptions").unwrap();
    let mut b = Blob::parse(&hex(v.blob)).unwrap();
    // a weekly series on Mondays does not generate the exception's date (a Friday)
    b.pattern = Pattern::Weekly { interval: 1, days: 2, first_day: Weekday::Monday };
    let mut item = item_of(v);
    b.apply_to_item(&mut item, &zone()).unwrap();
    assert!(item.exceptions.is_empty());
}

#[test]
fn other_calendars_are_parsed_but_not_applied() {
    let v = VECTORS.iter().find(|v| v.name == "monthly").unwrap();
    let mut raw = hex(v.blob);
    raw[6] = 10; // HjMonth
    let b = Blob::parse(&raw).unwrap();
    assert!(matches!(b.pattern, Pattern::Monthly { cal: Cal::Hijri, .. }));
    let mut item = item_of(v);
    assert!(matches!(b.apply_to_item(&mut item, &zone()), Err(Error::Unsupported(_))));
    assert!(item.recurrence.is_none());
}

#[test]
fn model_to_blob_for_a_utc_series() {
    let mut item = CalendarItem { start: Some(utc("2026-12-04T09:00:00")), end: Some(utc("2026-12-04T09:30:00")), ..Default::default() };
    item.recurrence = Some(Recurrence {
        pattern: RecurrencePattern::Weekly { days: vec![Weekday::Monday, Weekday::Friday] },
        interval: 1,
        range: RecurrenceRange::Count { occurrences: 4 },
        first_day_of_week: Some(Weekday::Monday),
    });
    let b = Blob::from_item(&item, &Zone::utc()).unwrap();
    // the Friday is the first occurrence; the series ends on Monday the 14th
    assert_eq!(b.start_date, NaiveDate::from_ymd_opt(2026, 12, 4).unwrap());
    assert_eq!(b.end_date, NaiveDate::from_ymd_opt(2026, 12, 14).unwrap());
    assert_eq!(b.range, Range::Numbered(4));
    let again = Blob::parse(&b.to_bytes()).unwrap();
    assert_eq!(again, b);
}

#[test]
fn mapi_props_of_an_item_match_the_lab() {
    let now = utc("2026-12-05T11:00:00");
    for v in VECTORS {
        let mut item = item_of(v);
        Blob::parse(&hex(v.blob)).unwrap().apply_to_item(&mut item, &zone()).unwrap();
        // a series whose item start is not the first occurrence still reports the first occurrence
        let p = MapiProps::of(&item, now).unwrap_or_else(|e| panic!("{}: {e}", v.name));
        assert_eq!(p.blob, hex(v.blob), "{}", v.name);
        assert_eq!(p.pattern_text, v.text, "{}", v.name);
        assert_eq!(p.clip_start, utc(v.clip_start), "{}", v.name);
        assert_eq!(p.clip_end, utc(v.clip_end), "{}", v.name);
        assert_eq!(p.start, utc(v.start), "{}", v.name);
        assert_eq!(p.end, utc(v.end), "{}", v.name);
        assert_eq!(p.tz_struct.to_vec(), hex(TZ_STRUCT));
        assert_eq!(p.tz_definition, hex(TZ_DEFINITION));
        assert_eq!(p.tz_description, TZ_DESCRIPTION);
    }
}

#[test]
fn zone_names_cover_the_windows_zones() {
    assert_eq!(zone_display_name("UTC"), Some("(UTC) Coordinated Universal Time"));
    assert_eq!(zone_display_name("Pacific Standard Time"), Some("(UTC-08:00) Pacific Time (US & Canada)"));
    assert_eq!(zone_display_name("No Such Zone"), None);
}
