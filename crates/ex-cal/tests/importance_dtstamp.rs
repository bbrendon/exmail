//! `Importance` and `DTSTAMP` selection in the iCalendar mapping.

use chrono::{DateTime, TimeZone as _, Utc};
use ex_cal::ical::{Calendar, ExportOptions, ImportOptions, Method, calendar_from_item, items_from_calendar};
use ex_cal::Zone;
use ex_pim::{CalendarItem, Importance};

fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
}

fn export_text(item: &CalendarItem, opts: ExportOptions) -> String {
    calendar_from_item(item, &opts).to_text()
}

fn base() -> CalendarItem {
    CalendarItem { uid: "imp@x".into(), start: Some(utc(2026, 12, 7, 8, 0)), end: Some(utc(2026, 12, 7, 9, 0)), ..Default::default() }
}

#[test]
fn importance_is_exported_and_imported() {
    let now = utc(2026, 12, 4, 0, 0);
    for (imp, prio, cdo) in [(Importance::High, 1, 2), (Importance::Normal, 5, 1), (Importance::Low, 9, 0)] {
        let item = CalendarItem { importance: imp, ..base() };
        let text = export_text(&item, ExportOptions::new(now));
        assert!(text.contains(&format!("PRIORITY:{prio}\r\n")), "{text}");
        assert!(text.contains(&format!("X-MICROSOFT-CDO-IMPORTANCE:{cdo}\r\n")), "{text}");
        let back = items_from_calendar(&Calendar::parse(&text).unwrap(), &ImportOptions::new(Zone::utc(), now));
        assert_eq!(back[0].item.importance, imp);
    }
}

#[test]
fn importance_import_rules() {
    let now = utc(2026, 12, 4, 0, 0);
    let ics = |extra: &str| format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:p\r\nDTSTAMP:20261201T100000Z\r\nDTSTART:20261207T080000Z\r\n{extra}END:VEVENT\r\nEND:VCALENDAR\r\n");
    let imp = |extra: &str| items_from_calendar(&Calendar::parse(&ics(extra)).unwrap(), &ImportOptions::new(Zone::utc(), now))[0].item.importance;
    assert_eq!(imp("PRIORITY:3\r\n"), Importance::High);
    assert_eq!(imp("PRIORITY:7\r\n"), Importance::Low);
    assert_eq!(imp("PRIORITY:5\r\n"), Importance::Normal);
    assert_eq!(imp(""), Importance::Normal);
    assert_eq!(imp("PRIORITY:1\r\nX-MICROSOFT-CDO-IMPORTANCE:0\r\n"), Importance::Low);
    assert_eq!(imp("X-MICROSOFT-CDO-IMPORTANCE:2\r\nPRIORITY:9\r\n"), Importance::High);
    assert_eq!(imp("X-MICROSOFT-CDO-IMPORTANCE:junk\r\nPRIORITY:1\r\n"), Importance::Normal);
}

#[test]
fn dtstamp_choice_follows_exchange() {
    let now = utc(2026, 12, 4, 0, 0);
    let (owner, attendee, modified) = (utc(2026, 12, 1, 1, 0), utc(2026, 12, 2, 2, 0), utc(2026, 12, 3, 3, 0));
    let mut item = base();
    let stamp = |item: &CalendarItem, m: Option<Method>| {
        let mut o = ExportOptions::new(now);
        o.method = m;
        export_text(item, o)
    };
    assert!(stamp(&item, None).contains("DTSTAMP:20261204T000000Z"));
    item.last_modified = Some(modified);
    assert!(stamp(&item, None).contains("DTSTAMP:20261203T030000Z"));
    item.dtstamp = Some(owner);
    item.attendee_critical_change = Some(attendee);
    assert!(stamp(&item, Some(Method::Request)).contains("DTSTAMP:20261201T010000Z"));
    assert!(stamp(&item, Some(Method::Reply)).contains("DTSTAMP:20261202T020000Z"));
    item.attendee_critical_change = None;
    assert!(stamp(&item, Some(Method::Reply)).contains("DTSTAMP:20261203T030000Z"));
}

#[test]
fn stored_json_without_new_fields_is_normal() {
    let c: CalendarItem = serde_json::from_str(r#"{"subject":"x"}"#).unwrap();
    assert_eq!(c.importance, Importance::Normal);
    assert!(!serde_json::to_string(&c).unwrap().contains("importance"));
}

#[test]
fn do_not_forward_and_disallow_counter_round_trip() {
    let now = utc(2026, 12, 4, 0, 0);
    let ics = |extra: &str| format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:p\r\nDTSTAMP:20261201T100000Z\r\nDTSTART:20261207T080000Z\r\n{extra}END:VEVENT\r\nEND:VCALENDAR\r\n");
    let imp = |extra: &str| items_from_calendar(&Calendar::parse(&ics(extra)).unwrap(), &ImportOptions::new(Zone::utc(), now)).remove(0).item;
    let item = imp("X-MICROSOFT-DONOTFORWARDMEETING:TRUE\r\nX-MICROSOFT-DISALLOW-COUNTER:true\r\n");
    assert_eq!(item.extra.get("do_not_forward").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(item.allow_new_time_proposal, Some(false));
    let item = imp("X-MICROSOFT-DONOTFORWARDMEETING:FALSE\r\nX-MICROSOFT-DISALLOW-COUNTER:FALSE\r\n");
    assert_eq!(item.extra.get("do_not_forward").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(item.allow_new_time_proposal, Some(true));
    let item = imp("X-MICROSOFT-DONOTFORWARDMEETING:yes\r\nX-MICROSOFT-DISALLOW-COUNTER:1\r\n");
    assert!(item.extra.get("do_not_forward").is_none());
    assert_eq!(item.allow_new_time_proposal, None);
    let mut out = CalendarItem { allow_new_time_proposal: Some(false), ..base() };
    out.extra.insert("do_not_forward".into(), serde_json::json!(true));
    let text = export_text(&out, ExportOptions::new(now));
    assert!(text.contains("X-MICROSOFT-DONOTFORWARDMEETING:TRUE\r\n"), "{text}");
    assert!(text.contains("X-MICROSOFT-DISALLOW-COUNTER:TRUE\r\n"), "{text}");
}
