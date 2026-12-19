//! The iCalendar text of a lab Exchange (2019, build 2562) against ex-cal's export. The fixtures were captured by
//! `tests/live/cal_send_series.py`; the RRULE table by `tests/live/cal_rrule_export.py`.
use chrono::{DateTime, TimeZone as _, Utc};
use ex_cal::Zone;
use ex_cal::ical::{Calendar, ExportOptions, TzidStyle, calendar_from_item};
use ex_cal::itip::{self, Action, ProcessContext};
use ex_pim::{BusyStatus, CalendarItem, Recurrence, RecurrencePattern, RecurrenceRange, Weekday};

fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
}

fn unfold(s: &str) -> Vec<String> {
    s.replace("\r\n ", "").replace("\n ", "").lines().map(|l| l.trim_end_matches('\r').to_owned()).collect()
}

/// The organizer's item behind a message of the lab (what the organizer's mailbox holds).
fn organizer_item(name: &str) -> CalendarItem {
    let text = std::fs::read_to_string(format!("{}/tests/fixtures/exchange/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let ctx = ProcessContext::new(&["nobody@invalid.test"], utc(2026, 12, 5, 8, 22), Zone::utc());
    let out = itip::process(&Calendar::parse(&text).unwrap(), &[], &ctx);
    let Action::Create(mut item) = out[0].action.clone() else { panic!("{:?}", out[0].action) };
    item.is_received = false;
    item.extra.remove("intended_busy");
    if item.busy == BusyStatus::Tentative {
        item.busy = BusyStatus::Busy;
    }
    item
}

fn opts() -> ExportOptions {
    let mut o = ExportOptions::new(utc(2026, 12, 5, 8, 22));
    o.tzid_style = TzidStyle::Windows;
    o.language = Some("en-US".into());
    o
}

#[test]
fn request_is_the_text_exchange_writes() {
    let item = organizer_item("request_weekly.ics");
    let got = itip::request(&item, false, &opts()).unwrap().calendar.to_text();
    let want = std::fs::read_to_string(format!("{}/tests/fixtures/exchange/request_weekly.ics", env!("CARGO_MANIFEST_DIR"))).unwrap();
    assert_eq!(unfold(&got), unfold(&want), "\n{got}");
    // Exchange folds nothing it does not have to: the longest line of the lab text is 75 octets or less.
    assert!(got.split("\r\n").all(|l| l.len() <= 75));
}

#[test]
fn cancelled_occurrence_is_the_text_exchange_writes() {
    let mut item = organizer_item("request_weekly.ics");
    item.sequence = 1; // the lab series had been sent and updated before
    let mut o = opts();
    o.now = utc(2026, 12, 5, 8, 26);
    let msg = itip::cancel_occurrence(&item, utc(2026, 12, 28, 8, 0), &o).unwrap();
    assert_eq!(msg.subject, "Canceled: calaudit 002627");
    let got = unfold(&msg.calendar.to_text());
    let want = unfold(&std::fs::read_to_string(format!("{}/tests/fixtures/exchange/cancel_occurrence.ics", env!("CARGO_MANIFEST_DIR"))).unwrap());
    // DTSTAMP is the time of sending.
    let strip = |v: Vec<String>| v.into_iter().filter(|l| !l.starts_with("DTSTAMP")).collect::<Vec<_>>();
    assert_eq!(strip(got.clone()), strip(want), "\n{}", got.join("\n"));
}

#[test]
fn rrule_text_per_pattern() {
    let w = |d: &[Weekday]| d.to_vec();
    type Case = (&'static str, RecurrencePattern, u32, RecurrenceRange, Option<Weekday>, &'static str);
    let cases: Vec<Case> = vec![
        ("daily", RecurrencePattern::Daily, 2, RecurrenceRange::Count { occurrences: 5 }, None, "FREQ=DAILY;COUNT=5;INTERVAL=2"),
        ("weekly", RecurrencePattern::Weekly { days: w(&[Weekday::Monday, Weekday::Friday]) }, 1, RecurrenceRange::Count { occurrences: 6 }, Some(Weekday::Monday), "FREQ=WEEKLY;COUNT=6;INTERVAL=1;BYDAY=MO,FR;WKST=MO"),
        ("weekly default week start", RecurrencePattern::Weekly { days: w(&[Weekday::Tuesday]) }, 2, RecurrenceRange::NoEnd, None, "FREQ=WEEKLY;INTERVAL=2;BYDAY=TU;WKST=SU"),
        ("monthly day", RecurrencePattern::MonthlyByDate { day: 15 }, 1, RecurrenceRange::Count { occurrences: 4 }, None, "FREQ=MONTHLY;COUNT=4;INTERVAL=1;BYMONTHDAY=15"),
        ("monthly 31st stays 31", RecurrencePattern::MonthlyByDate { day: 31 }, 1, RecurrenceRange::Count { occurrences: 4 }, None, "FREQ=MONTHLY;COUNT=4;INTERVAL=1;BYMONTHDAY=31"),
        ("monthly nth", RecurrencePattern::MonthlyByWeekday { week: 2, days: w(&[Weekday::Tuesday]) }, 1, RecurrenceRange::Count { occurrences: 4 }, None, "FREQ=MONTHLY;COUNT=4;INTERVAL=1;BYDAY=2TU"),
        ("monthly last", RecurrencePattern::MonthlyByWeekday { week: 5, days: w(&[Weekday::Friday]) }, 3, RecurrenceRange::Count { occurrences: 4 }, None, "FREQ=MONTHLY;COUNT=4;INTERVAL=3;BYDAY=-1FR"),
        ("monthly first weekday", RecurrencePattern::MonthlyByWeekday { week: 1, days: w(&[Weekday::Monday, Weekday::Tuesday, Weekday::Wednesday, Weekday::Thursday, Weekday::Friday]) }, 1, RecurrenceRange::Count { occurrences: 4 }, None, "FREQ=MONTHLY;COUNT=4;INTERVAL=1;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=1"),
        ("yearly", RecurrencePattern::YearlyByDate { month: 3, day: 20 }, 1, RecurrenceRange::Count { occurrences: 3 }, None, "FREQ=YEARLY;COUNT=3;INTERVAL=1;BYMONTHDAY=20;BYMONTH=3"),
        ("yearly nth", RecurrencePattern::YearlyByWeekday { month: 11, week: 4, days: w(&[Weekday::Thursday]) }, 1, RecurrenceRange::Count { occurrences: 3 }, None, "FREQ=YEARLY;COUNT=3;INTERVAL=1;BYDAY=4TH;BYMONTH=11"),
    ];
    for (name, pattern, interval, range, first, want) in cases {
        let item = CalendarItem {
            subject: name.into(),
            start: Some(utc(2026, 12, 28, 8, 0)),
            end: Some(utc(2026, 12, 28, 9, 0)),
            timezone: Some("W. Europe Standard Time".into()),
            recurrence: Some(Recurrence { pattern, interval, range, first_day_of_week: first }),
            ..Default::default()
        };
        let text = calendar_from_item(&item, &opts()).to_text();
        let rrules: Vec<&str> = text.split("\r\n").filter(|l| l.starts_with("RRULE:")).collect();
        assert!(rrules.contains(&format!("RRULE:{want}").as_str()), "{name}: {rrules:?}");
    }
}

#[test]
fn reply_is_the_text_exchange_writes() {
    // The attendee's reply of a series (tests/live/cal_reply.py): same properties in the same order, other data.
    let text = std::fs::read_to_string(format!("{}/tests/fixtures/exchange/request_weekly.ics", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let ctx = ProcessContext::new(&["reatest2@contoso.com"], utc(2026, 12, 5, 8, 22), Zone::utc());
    let out = itip::process(&Calendar::parse(&text).unwrap(), &[], &ctx);
    let Action::Create(item) = out[0].action.clone() else { panic!() };
    let r = itip::respond(&item, "reatest2@contoso.com", ex_pim::ResponseStatus::Accepted, Some("comment text"), &opts()).unwrap();
    let m = r.reply.unwrap();
    assert_eq!(m.subject, "Accepted: calaudit 002627");
    let names = |t: &str| {
        let mut in_event = false;
        unfold(t)
            .into_iter()
            .filter_map(|l| {
                if l == "BEGIN:VEVENT" {
                    in_event = true;
                }
                let n = l.split([':', ';']).next().unwrap().to_owned();
                (in_event && l != "BEGIN:VEVENT" && l != "END:VEVENT").then_some(n)
            })
            .collect::<Vec<_>>()
    };
    let want = std::fs::read_to_string(format!("{}/tests/fixtures/exchange/reply_series.ics", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let got = m.calendar.to_text();
    assert_eq!(names(&got), names(&want), "\n{got}");
    let lines = unfold(&got);
    assert!(lines.contains(&"ATTENDEE;PARTSTAT=ACCEPTED;CN=REA Test reatest2:MAILTO:reatest2@contoso.com".to_owned()));
    assert!(lines.contains(&"COMMENT;LANGUAGE=en-US:comment text".to_owned()));
    assert!(lines.contains(&"X-MICROSOFT-CDO-BUSYSTATUS:BUSY".to_owned()));
    assert!(lines.contains(&"STATUS:CONFIRMED".to_owned()) && lines.contains(&"TRANSP:OPAQUE".to_owned()));
}
