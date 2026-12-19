//! iCalendar parsing and mapping against invitations shaped like those of Outlook/Exchange, Gmail, Apple Calendar
//! and Thunderbird (crafted from public documentation of the formats; no third-party test data).

use chrono::{DateTime, TimeZone as _, Utc};
use ex_cal::goid::GlobalObjectId;
use ex_cal::ical::{Calendar, ExportOptions, ImportOptions, Imported, Method, TzidStyle, calendar_from_item, items_from_calendar};
use ex_cal::{Zone, expand};
use ex_pim::{AttendeeKind, BusyStatus, Recurrence, RecurrencePattern, RecurrenceRange, ResponseStatus, Sensitivity, Weekday};

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
}

fn import(name: &str) -> Vec<Imported> {
    let cal = Calendar::parse(&fixture(name)).unwrap();
    items_from_calendar(&cal, &ImportOptions::new(Zone::utc(), utc(2026, 12, 4, 0, 0)))
}

#[test]
fn outlook_weekly_request() {
    let got = import("outlook_request_weekly.ics");
    assert_eq!(got.len(), 1);
    let Imported { item: c, method, warnings, .. } = &got[0];
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(*method, Some(Method::Request));
    assert_eq!(c.subject, "Weekly sync");
    assert_eq!(c.location, "Room 4.12");
    assert_eq!(c.timezone.as_deref(), Some("W. Europe Standard Time"));
    assert_eq!(c.start, Some(utc(2026, 12, 7, 8, 0)));
    assert_eq!(c.end, Some(utc(2026, 12, 7, 9, 0)));
    assert_eq!(c.reminder_minutes, Some(15));
    assert_eq!(c.busy, BusyStatus::Tentative);
    assert_eq!(c.sensitivity, Sensitivity::Normal);
    assert!(c.is_meeting && !c.is_cancelled);
    assert_eq!(c.sequence, 0);
    assert_eq!(c.dtstamp, Some(utc(2026, 12, 1, 10, 15)));
    assert_eq!(c.organizer.as_ref().unwrap().email, "alice@contoso.test");
    assert_eq!(c.organizer.as_ref().unwrap().name, "Alice Example");
    assert_eq!(c.attendees.len(), 3);
    assert_eq!(c.attendees[1].kind, AttendeeKind::Optional);
    assert_eq!(c.attendees[2].kind, AttendeeKind::Resource);
    assert_eq!(c.attendees[0].response, ResponseStatus::NotResponded);
    assert_eq!(c.response_requested, Some(true));
    assert_eq!(c.extra["owner_appt_id"], 2118234601_i64);
    assert_eq!(c.body.as_ref().unwrap().text, "Weekly sync\nAgenda: status, risks, next steps\n\n");
    // UID / GlobalObjectId: the hex UID is the id itself.
    assert!(c.uid.starts_with("040000008200E00074C5B7101A82E008"));
    let g = GlobalObjectId::from_base64(c.global_object_id.as_deref().unwrap()).unwrap();
    assert_eq!(g.uid(), c.uid);
    // Recurrence and DST: Mondays 09:00 Berlin until 2027-03-29 07:00Z (inclusive, 09:00 CEST).
    assert_eq!(c.recurrence, Some(Recurrence { pattern: RecurrencePattern::Weekly { days: vec![Weekday::Monday] }, interval: 1, range: RecurrenceRange::Until { date: utc(2027, 3, 29, 7, 0) }, first_day_of_week: Some(Weekday::Monday) }));
    let occ = expand(c, utc(2026, 12, 1, 0, 0), utc(2027, 4, 30, 0, 0));
    assert_eq!(occ.len(), 17);
    assert_eq!(occ[0].start, utc(2026, 12, 7, 8, 0));
    assert_eq!(occ[16].start, utc(2027, 3, 29, 7, 0));
    assert_eq!(occ[15].start, utc(2027, 3, 22, 8, 0));
}

#[test]
fn outlook_single_occurrence_cancel_has_no_master() {
    let got = import("outlook_exception_and_cancel.ics");
    assert_eq!(got.len(), 1);
    let g = &got[0];
    assert_eq!(g.method, Some(Method::Cancel));
    assert_eq!(g.recurrence_id, Some(utc(2026, 12, 14, 8, 0)));
    assert!(g.item.is_cancelled);
    assert_eq!(g.item.sequence, 1);
    assert_eq!(g.item.busy, BusyStatus::Free);
    // Same UID as the series request.
    let series = import("outlook_request_weekly.ics");
    assert_eq!(g.item.uid, series[0].item.uid);
    assert_eq!(g.item.global_object_id, series[0].item.global_object_id);
}

#[test]
fn gmail_request() {
    let g = &import("gmail_request.ics")[0];
    let c = &g.item;
    assert_eq!(c.uid, "7h2q9k3b1v0m4x8z5n6c@google.com");
    assert_eq!(GlobalObjectId::from_base64(c.global_object_id.as_deref().unwrap()).unwrap().uid(), c.uid);
    assert_eq!(c.timezone.as_deref(), Some("UTC"));
    assert_eq!((c.start, c.end), (Some(utc(2026, 12, 8, 14, 0)), Some(utc(2026, 12, 8, 15, 0))));
    assert_eq!(c.attendees.len(), 3);
    assert_eq!(c.attendees[0].response, ResponseStatus::Accepted);
    assert_eq!(c.attendees[2].kind, AttendeeKind::Resource);
    assert_eq!(c.attendees[2].response, ResponseStatus::Accepted);
    assert_eq!(c.reminder_minutes, Some(30));
    assert_eq!(c.extra["owner_appt_id"], -1234567890_i64);
    assert!(c.body.as_ref().unwrap().text.contains("meet.google.com"));
    assert!(c.body.as_ref().unwrap().text.contains("carol@gmail.test, or view"));
    assert_eq!(c.attendee_details.iter().find(|d| d.email.starts_with("c_188")).unwrap().cutype.as_deref(), Some("RESOURCE"));
}

#[test]
fn gmail_series_with_exdate_and_override() {
    let got = import("gmail_recurring_with_exception.ics");
    assert_eq!(got.len(), 1);
    let c = &got[0].item;
    assert_eq!(c.timezone.as_deref(), Some("Eastern Standard Time"));
    assert_eq!(c.recurrence.as_ref().unwrap().range, RecurrenceRange::Count { occurrences: 8 });
    assert_eq!(c.deleted_occurrences, vec![utc(2026, 11, 24, 15, 0)]);
    assert_eq!(c.exceptions.len(), 1);
    let x = &c.exceptions[0];
    assert_eq!(x.original_start, Some(utc(2026, 11, 10, 15, 0)));
    assert_eq!(x.start, Some(utc(2026, 11, 10, 19, 0)));
    assert_eq!(x.subject, "Standup (afternoon)");
    assert_eq!(x.location, "Room 9");
    let occ = expand(c, utc(2026, 11, 1, 0, 0), utc(2027, 1, 31, 0, 0));
    let starts: Vec<_> = occ.iter().map(|o| o.start).collect();
    // Nov 3, Nov 10 (moved), [Nov 24 deleted], Dec 1, 8, 15, 22 (EST all along: DST ended Nov 1).
    assert_eq!(starts, vec![utc(2026, 11, 3, 15, 0), utc(2026, 11, 10, 19, 0), utc(2026, 11, 17, 15, 0), utc(2026, 12, 1, 15, 0), utc(2026, 12, 8, 15, 0), utc(2026, 12, 15, 15, 0), utc(2026, 12, 22, 15, 0)]);
}

#[test]
fn apple_request() {
    let c = &import("apple_request.ics")[0].item;
    assert_eq!(c.subject, "Coffee");
    assert_eq!(c.location, "Cafe Central\nHauptstrasse 1");
    assert_eq!(c.timezone.as_deref(), Some("W. Europe Standard Time"));
    assert_eq!(c.start, Some(utc(2026, 12, 9, 9, 30)));
    assert_eq!(c.organizer.as_ref().unwrap().name, "Dana Apple");
    assert_eq!(c.reminder_minutes, Some(60));
    assert_eq!(c.attendees[0].name, "Bob Builder");
    assert_eq!(c.attendees[0].email, "bob@contoso.test");
    // A REQUEST is Tentative and keeps the data's status as the intended one.
    assert_eq!(c.busy, BusyStatus::Tentative);
    assert_eq!(c.extra.get("intended_busy").and_then(|v| v.as_str()), Some("BUSY"));
    assert!(c.uid.starts_with("8D2C1E5F"));
}

#[test]
fn thunderbird_request_and_old_tzid() {
    let c = &import("thunderbird_request.ics")[0].item;
    assert_eq!(c.subject, "Design review");
    assert_eq!(c.start, Some(utc(2026, 12, 11, 14, 0)));
    assert_eq!(c.attendees.iter().find(|a| a.email == "room1@contoso.test").unwrap().kind, AttendeeKind::Resource);
    let d = c.attendee_details.iter().find(|d| d.email == "room1@contoso.test").unwrap();
    assert_eq!(d.cutype.as_deref(), Some("ROOM"));
    let o = &import("thunderbird_old_tzid.ics")[0].item;
    assert_eq!(o.start, Some(utc(2026, 7, 1, 8, 0)));
    assert_eq!(o.timezone.as_deref(), Some("W. Europe Standard Time"));
}

#[test]
fn outlook_all_day() {
    let c = &import("outlook_allday.ics")[0].item;
    assert!(c.all_day);
    assert_eq!(c.busy, BusyStatus::Free);
    assert_eq!((c.start, c.end), (Some(utc(2026, 12, 24, 0, 0)), Some(utc(2026, 12, 28, 0, 0))));
    assert!(!c.is_meeting);
    // Re-exported as DATE values, end exclusive.
    let text = calendar_from_item(c, &ExportOptions::new(utc(2026, 12, 4, 0, 0))).to_text();
    assert!(text.contains("DTSTART;VALUE=DATE:20261224"), "{text}");
    assert!(text.contains("DTEND;VALUE=DATE:20261228"));
    assert!(text.contains("X-MICROSOFT-CDO-ALLDAYEVENT:TRUE"));
    assert!(text.contains("TRANSP:TRANSPARENT"));
}

#[test]
fn all_day_in_a_zone_is_midnight_there() {
    let cal = Calendar::parse(&fixture("outlook_allday.ics")).unwrap();
    let got = items_from_calendar(&cal, &ImportOptions::new(Zone::resolve("Europe/Berlin").unwrap(), utc(2026, 12, 4, 0, 0)));
    let c = &got[0].item;
    assert_eq!(c.start, Some(utc(2026, 12, 23, 23, 0)));
    assert_eq!(c.timezone.as_deref(), Some("W. Europe Standard Time"));
}

#[test]
fn round_trip_through_text_keeps_the_item() {
    for name in ["outlook_request_weekly.ics", "gmail_request.ics", "gmail_recurring_with_exception.ics", "apple_request.ics", "thunderbird_request.ics", "outlook_allday.ics"] {
        let first = &import(name)[0].item;
        for style in [TzidStyle::Iana, TzidStyle::Windows] {
            let mut opts = ExportOptions::new(utc(2026, 12, 4, 0, 0));
            opts.tzid_style = style;
            let text = calendar_from_item(first, &opts).to_text();
            let cal = Calendar::parse(&text).unwrap_or_else(|e| panic!("{name}: {e}\n{text}"));
            let again = &items_from_calendar(&cal, &ImportOptions::new(Zone::utc(), utc(2026, 12, 4, 0, 0)))[0].item;
            let mut a = first.clone();
            let mut b = again.clone();
            // Normalisations the wire form implies.
            for x in [&mut a, &mut b] {
                x.dtstamp = None;
                x.extra.remove("owner_appt_id");
            }
            assert_eq!(a.subject, b.subject, "{name}");
            assert_eq!((a.start, a.end, a.all_day), (b.start, b.end, b.all_day), "{name} {style:?}");
            assert_eq!(a.recurrence, b.recurrence, "{name}");
            assert_eq!(a.deleted_occurrences, b.deleted_occurrences, "{name}");
            assert_eq!(a.exceptions, b.exceptions, "{name}");
            // Exchange writes PARTSTAT=NEEDS-ACTION for everything but replies: responses do not survive the text.
            for x in [&mut a, &mut b] {
                for at in &mut x.attendees {
                    at.response = ex_pim::ResponseStatus::NotResponded;
                }
            }
            assert_eq!(a.attendees, b.attendees, "{name}");
            assert_eq!(a.organizer, b.organizer, "{name}");
            assert_eq!((a.busy, a.location.clone(), a.reminder_minutes, a.uid.clone(), a.timezone.clone()), (b.busy, b.location.clone(), b.reminder_minutes, b.uid.clone(), b.timezone.clone()), "{name}");
            assert_eq!(a.global_object_id, b.global_object_id, "{name}");
            assert_eq!(a.body, b.body, "{name}");
        }
    }
}

#[test]
fn export_shape_for_outlook_and_others() {
    let c = &import("gmail_recurring_with_exception.ics")[0].item;
    let mut o = ExportOptions::new(utc(2026, 12, 4, 0, 0)).method(Method::Request);
    let text = calendar_from_item(c, &o).to_text();
    assert!(text.contains("METHOD:REQUEST\r\n"));
    assert!(text.contains("DTSTART;TZID=America/New_York:20261103T100000\r\n"), "{text}");
    assert!(text.contains("RRULE:FREQ=WEEKLY;COUNT=8;INTERVAL=1;BYDAY=TU;WKST="), "{text}");
    assert!(text.contains("EXDATE;TZID=America/New_York:20261124T100000"));
    assert!(text.contains("RECURRENCE-ID;TZID=America/New_York:20261110T100000"));
    assert!(text.contains("BEGIN:VTIMEZONE\r\nTZID:America/New_York"));
    assert!(text.replace("\r\n ", "").contains("ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=bob@contoso.test:MAILTO:bob@contoso.test"), "{text}");
    assert!(text.contains("X-MICROSOFT-CDO-BUSYSTATUS:TENTATIVE"), "{text}");
    assert!(text.contains("X-MICROSOFT-CDO-INTENDEDSTATUS:BUSY"), "{text}");
    assert!(text.contains("X-MICROSOFT-CDO-INSTTYPE:1"));
    assert!(text.contains("X-MICROSOFT-CDO-INSTTYPE:3"));
    for l in text.split("\r\n") {
        assert!(l.len() <= 75);
    }
    o.tzid_style = TzidStyle::Windows;
    let text = calendar_from_item(c, &o).to_text();
    assert!(text.contains("DTSTART;TZID=Eastern Standard Time:20261103T100000"), "{text}");
    assert!(text.contains("TZID:Eastern Standard Time\r\n"));
}

#[test]
fn unsupported_rrule_is_kept_not_lost() {
    let text = "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nUID:x1\nDTSTART:20261204T090000Z\nDTEND:20261204T100000Z\nRRULE:FREQ=YEARLY;BYWEEKNO=20;BYDAY=MO\nSUMMARY:Odd\nEND:VEVENT\nEND:VCALENDAR\n";
    let got = items_from_calendar(&Calendar::parse(text).unwrap(), &ImportOptions::new(Zone::utc(), utc(2026, 12, 4, 0, 0)));
    assert!(got[0].item.recurrence.is_none());
    assert_eq!(got[0].item.extra["ical_rrule"], "FREQ=YEARLY;BYWEEKNO=20;BYDAY=MO");
    assert_eq!(got[0].warnings.len(), 1);
}

#[test]
fn unknown_tzid_reads_in_the_default_zone_with_a_warning() {
    let text = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:x2\nDTSTART;TZID=Mars/Olympus:20261204T090000\nDTEND;TZID=Mars/Olympus:20261204T100000\nSUMMARY:S\nEND:VEVENT\nEND:VCALENDAR\n";
    let got = items_from_calendar(&Calendar::parse(text).unwrap(), &ImportOptions::new(Zone::resolve("Europe/Berlin").unwrap(), utc(2026, 12, 4, 0, 0)));
    assert_eq!(got[0].item.start, Some(utc(2026, 12, 4, 8, 0)));
    assert!(got[0].warnings.iter().any(|w| w.contains("Mars/Olympus")));
}

#[test]
fn hostile_and_truncated_input_never_panics() {
    for name in ["outlook_request_weekly.ics", "outlook_exception_and_cancel.ics", "gmail_recurring_with_exception.ics", "apple_request.ics", "thunderbird_request.ics"] {
        let full = fixture(name);
        let step = (full.len() / 150).max(1);
        let mut i = 0;
        while i < full.len() {
            if full.is_char_boundary(i)
                && let Ok(cal) = Calendar::parse(&full[..i]) {
                    let _ = items_from_calendar(&cal, &ImportOptions::new(Zone::utc(), utc(2026, 12, 4, 0, 0)));
                }
            i += step;
        }
    }
    for junk in ["", "\0\0\0", "BEGIN:VCALENDAR", "BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART:\nRRULE:FREQ=DAILY;INTERVAL=0\nEND:VEVENT", "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:a\nDTSTART:20261204T090000Z\nRRULE:FREQ=DAILY;INTERVAL=99999999999\nEND:VEVENT\nEND:VCALENDAR", "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:a\nDTSTART:99999999T999999Z\nDURATION:P9999999999999W\nEND:VEVENT\nEND:VCALENDAR"] {
        if let Ok(cal) = Calendar::parse(junk) {
            for i in items_from_calendar(&cal, &ImportOptions::new(Zone::utc(), utc(2026, 12, 4, 0, 0))) {
                let _ = expand(&i.item, utc(2026, 1, 1, 0, 0), utc(2027, 1, 1, 0, 0));
            }
        }
    }
}

#[test]
fn lf_only_and_crlf_give_the_same_result() {
    let lf = fixture("outlook_request_weekly.ics");
    let crlf = lf.replace('\n', "\r\n");
    let opts = ImportOptions::new(Zone::utc(), utc(2026, 12, 4, 0, 0));
    assert_eq!(items_from_calendar(&Calendar::parse(&lf).unwrap(), &opts), items_from_calendar(&Calendar::parse(&crlf).unwrap(), &opts));
}
