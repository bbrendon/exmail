//! iTIP flows between an organizer, attendees and a resource mailbox, through the wire format.

use chrono::{DateTime, Duration, TimeZone as _, Utc};
use ex_cal::busy::{BookingPolicy, ConflictOptions, Decision, check_conflicts};
use ex_cal::ical::{Calendar, ExportOptions, Method};
use ex_cal::itip::*;
use ex_cal::{Zone, expand};
use ex_pim::{Attendee, AttendeeKind, BusyStatus, CalendarItem, Person, Recurrence, RecurrencePattern, RecurrenceRange, ResponseStatus, Weekday};

fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
}

fn t0() -> DateTime<Utc> {
    utc(2026, 12, 1, 10, 0)
}

fn alice() -> Person {
    Person { name: "Alice".into(), email: "alice@contoso.test".into() }
}

fn att(email: &str, kind: AttendeeKind) -> Attendee {
    Attendee { name: email.split('@').next().unwrap().to_owned(), email: email.into(), kind, response: ResponseStatus::Unknown }
}

fn opts(now: DateTime<Utc>) -> ExportOptions {
    ExportOptions::new(now)
}

fn ctx(me: &str, now: DateTime<Utc>) -> ProcessContext {
    ProcessContext::new(&[me], now, Zone::utc())
}

fn weekly_meeting() -> CalendarItem {
    prepare_new(
        CalendarItem {
            subject: "Weekly sync".into(),
            location: "Room 1".into(),
            start: Some(utc(2026, 12, 7, 8, 0)),
            end: Some(utc(2026, 12, 7, 9, 0)),
            timezone: Some("W. Europe Standard Time".into()),
            attendees: vec![att("bob@contoso.test", AttendeeKind::Required), att("carl@contoso.test", AttendeeKind::Optional), att("room1@contoso.test", AttendeeKind::Resource)],
            recurrence: Some(Recurrence { pattern: RecurrencePattern::Weekly { days: vec![Weekday::Monday] }, interval: 1, range: RecurrenceRange::Count { occurrences: 10 }, first_day_of_week: Some(Weekday::Sunday) }),
            reminder_minutes: Some(15),
            ..Default::default()
        },
        alice(),
        t0(),
    )
}

/// Sends through text, as a mail would.
fn over_the_wire(m: &Message) -> Calendar {
    Calendar::parse(&m.calendar.to_text()).unwrap()
}

fn only(mut v: Vec<Outcome>) -> Outcome {
    assert_eq!(v.len(), 1, "{v:?}");
    v.remove(0)
}

fn created(o: Outcome) -> CalendarItem {
    match o.action {
        Action::Create(c) => c,
        a => panic!("expected Create, got {a:?}"),
    }
}

fn replaced(o: Outcome) -> CalendarItem {
    match o.action {
        Action::Replace { item, .. } => item,
        a => panic!("expected Replace, got {a:?}"),
    }
}

#[test]
fn request_creates_a_tentative_item_for_the_attendee() {
    let m = weekly_meeting();
    assert_eq!(m.sequence, 0);
    assert!(m.uid.starts_with("040000008200E00074C5B7101A82E008"));
    let msg = request(&m, false, &opts(t0())).unwrap();
    assert_eq!(msg.method, Method::Request);
    assert_eq!(msg.from, "alice@contoso.test");
    assert_eq!(msg.to, vec!["bob@contoso.test", "carl@contoso.test", "room1@contoso.test"]);
    assert_eq!(msg.subject, "Weekly sync");
    assert_eq!(msg.class.class_name(), "IPM.Schedule.Meeting.Request");
    assert_eq!(msg.props.meeting_type, meeting_type::REQUEST);
    let out = only(process(&over_the_wire(&msg), &[], &ctx("bob@contoso.test", t0())));
    assert_eq!(out.message.as_ref().unwrap().message_class, "IPM.Schedule.Meeting.Request");
    let c = created(out);
    assert!(c.is_meeting && c.is_received && !c.is_cancelled);
    assert_eq!(c.busy, BusyStatus::Tentative);
    assert_eq!(c.my_response, Some(ResponseStatus::NotResponded));
    assert_eq!(c.extra["intended_busy"], "BUSY");
    assert_eq!(c.organizer.as_ref().unwrap().email, "alice@contoso.test");
    assert_eq!(c.uid, m.uid);
    assert_eq!(c.global_object_id, m.global_object_id);
    assert_eq!(c.start, m.start);
    assert_eq!(c.timezone.as_deref(), Some("W. Europe Standard Time"));
    assert_eq!(c.recurrence, m.recurrence);
    assert_eq!(c.attendees.len(), 3);
    assert!(c.attendees.iter().all(|a| a.response == ResponseStatus::NotResponded));
    // The organizer's own request echoed back is not processed.
    let own = only(process(&over_the_wire(&msg), std::slice::from_ref(&m), &ctx("alice@contoso.test", t0())));
    assert_eq!(own.action, Action::Ignore(IgnoreReason::OwnMessage));
}

#[test]
fn accept_reply_updates_the_organizer() {
    let m = weekly_meeting();
    let msg = request(&m, false, &opts(t0())).unwrap();
    let bob = created(only(process(&over_the_wire(&msg), &[], &ctx("bob@contoso.test", t0()))));
    let t1 = t0() + Duration::hours(1);
    let r = respond(&bob, "bob@contoso.test", ResponseStatus::Accepted, Some("See you"), &opts(t1)).unwrap();
    assert_eq!(r.item.busy, BusyStatus::Busy);
    assert_eq!(r.item.my_response, Some(ResponseStatus::Accepted));
    assert!(!r.remove_item);
    let reply = r.reply.unwrap();
    assert_eq!(reply.method, Method::Reply);
    assert_eq!(reply.to, vec!["alice@contoso.test"]);
    assert_eq!(reply.subject, "Accepted: Weekly sync");
    assert_eq!(reply.class, MeetingMessageClass::ResponsePositive);
    assert_eq!(reply.props.response_status, Some(3));
    let text = reply.calendar.to_text();
    assert!(text.contains("METHOD:REPLY"));
    assert!(text.contains("PARTSTAT=ACCEPTED"));
    assert!(text.contains("COMMENT:See you"));
    assert!(!text.contains("carl@contoso.test"), "only the responder is listed: {text}");

    let mut c = ctx("alice@contoso.test", t1);
    c.sender = Some("bob@contoso.test".into());
    let out = only(process(&over_the_wire(&reply), std::slice::from_ref(&m), &c));
    assert_eq!(out.reply_from, Some(("bob@contoso.test".into(), ResponseStatus::Accepted)));
    let org = replaced(out);
    assert_eq!(org.attendees[0].response, ResponseStatus::Accepted);
    assert_eq!(org.attendees[1].response, ResponseStatus::NotResponded);
    let d = org.attendee_details.iter().find(|d| d.email == "bob@contoso.test").unwrap();
    assert_eq!(d.reply_time, Some(t1));
    assert_eq!(d.comment.as_deref(), Some("See you"));

    // The same reply again changes nothing; an
    // older one, by more than a second, is out of date.
    let again = replaced(only(process(&over_the_wire(&reply), std::slice::from_ref(&org), &c)));
    assert_eq!(again.attendees, org.attendees);
    let older = respond(&bob, "bob@contoso.test", ResponseStatus::Declined, None, &opts(t0() + Duration::minutes(30))).unwrap().reply.unwrap();
    let o = only(process(&over_the_wire(&older), std::slice::from_ref(&org), &c));
    assert_eq!(o.action, Action::Ignore(IgnoreReason::Informational));

    // A sender that is not the attendee is refused.
    let mut evil = ctx("alice@contoso.test", t1);
    evil.sender = Some("mallory@evil.test".into());
    assert!(matches!(only(process(&over_the_wire(&reply), std::slice::from_ref(&m), &evil)).action, Action::Ignore(_)));
    // Tentative later wins over the earlier accept.
    let tent = respond(&r.item, "bob@contoso.test", ResponseStatus::Tentative, None, &opts(t1 + Duration::hours(1))).unwrap().reply.unwrap();
    assert_eq!(tent.class, MeetingMessageClass::ResponseTentative);
    let org2 = replaced(only(process(&over_the_wire(&tent), &[org], &c)));
    assert_eq!(org2.attendees[0].response, ResponseStatus::Tentative);
}

#[test]
fn decline_removes_the_item_and_no_reply_when_not_requested() {
    let mut m = weekly_meeting();
    let bob = created(only(process(&over_the_wire(&request(&m, false, &opts(t0())).unwrap()), &[], &ctx("bob@contoso.test", t0()))));
    let r = respond(&bob, "bob@contoso.test", ResponseStatus::Declined, None, &opts(t0())).unwrap();
    assert!(r.remove_item);
    assert_eq!(r.item.busy, BusyStatus::Free);
    assert_eq!(r.reply.as_ref().unwrap().class, MeetingMessageClass::ResponseNegative);
    // Organizer asked for no responses.
    m.response_requested = Some(false);
    let bob2 = created(only(process(&over_the_wire(&request(&m, false, &opts(t0())).unwrap()), &[], &ctx("bob@contoso.test", t0()))));
    assert!(respond(&bob2, "bob@contoso.test", ResponseStatus::Accepted, None, &opts(t0())).unwrap().reply.is_none());
    // Invalid responses and the organizer itself.
    assert!(respond(&bob, "bob@contoso.test", ResponseStatus::NotResponded, None, &opts(t0())).is_err());
    assert!(respond(&bob, "alice@contoso.test", ResponseStatus::Accepted, None, &opts(t0())).is_err());
}

#[test]
fn updates_are_ordered_by_sequence_and_dtstamp() {
    let m = weekly_meeting();
    let req0 = over_the_wire(&request(&m, false, &opts(t0())).unwrap());
    let bob = created(only(process(&req0, &[], &ctx("bob@contoso.test", t0()))));
    let accepted = respond(&bob, "bob@contoso.test", ResponseStatus::Accepted, None, &opts(t0())).unwrap().item;

    // Time change: critical, sequence 1, responses reset.
    let t1 = t0() + Duration::days(1);
    let mut edited = m.clone();
    edited.start = Some(utc(2026, 12, 7, 10, 0));
    edited.end = Some(utc(2026, 12, 7, 11, 0));
    let m1 = prepare_update(&m, edited, t1);
    assert_eq!(m1.sequence, 1);
    assert!(m1.attendees.iter().all(|a| a.response == ResponseStatus::NotResponded));
    let upd = request(&m1, true, &opts(t1)).unwrap();
    assert_eq!(upd.subject, "Weekly sync", "Exchange adds no Updated: prefix");
    assert_eq!(upd.props.meeting_type, meeting_type::FULL);
    let req1 = over_the_wire(&upd);
    let out = only(process(&req1, std::slice::from_ref(&accepted), &ctx("bob@contoso.test", t1)));
    assert!(out.critical);
    let b1 = replaced(out);
    assert_eq!(b1.start, Some(utc(2026, 12, 7, 10, 0)));
    assert_eq!(b1.sequence, 1);
    assert_eq!(b1.my_response, Some(ResponseStatus::NotResponded));
    assert_eq!(b1.busy, BusyStatus::Tentative);
    assert_eq!(b1.reminder_minutes, Some(15));

    // The old request arriving late is ignored.
    assert_eq!(only(process(&req0, std::slice::from_ref(&b1), &ctx("bob@contoso.test", t1))).action, Action::Ignore(IgnoreReason::Stale));
    let again = replaced(only(process(&req1, std::slice::from_ref(&b1), &ctx("bob@contoso.test", t1))));
    assert_eq!((again.start, again.sequence, again.my_response, again.busy), (b1.start, b1.sequence, b1.my_response, b1.busy));

    // Same sequence, newer DTSTAMP (location only): applied, responses stay.
    let b_acc = respond(&b1, "bob@contoso.test", ResponseStatus::Accepted, None, &opts(t1)).unwrap().item;
    let t2 = t1 + Duration::days(1);
    let mut edited = m1.clone();
    edited.location = "Room 2".into();
    let mut m2 = prepare_update(&m1, edited, t2);
    assert_eq!(m2.sequence, 2, "every send raises the sequence");
    // An informational update as other clients send it (Outlook): same sequence, newer DTSTAMP.
    m2.sequence = m1.sequence;
    let out = only(process(&over_the_wire(&request(&m2, true, &opts(t2)).unwrap()), std::slice::from_ref(&b_acc), &ctx("bob@contoso.test", t2)));
    assert!(!out.critical);
    assert_eq!(out.message.as_ref().unwrap().meeting_type, meeting_type::INFO);
    let b2 = replaced(out);
    assert_eq!(b2.location, "Room 2");
    assert_eq!(b2.my_response, Some(ResponseStatus::Accepted));
    assert_eq!(b2.busy, BusyStatus::Busy);

    // A reply to the outdated version is ignored by the organizer.
    let stale_reply = respond(&accepted, "bob@contoso.test", ResponseStatus::Accepted, None, &opts(t2)).unwrap().reply.unwrap();
    let mut c = ctx("alice@contoso.test", t2);
    c.sender = Some("bob@contoso.test".into());
    assert_eq!(only(process(&over_the_wire(&stale_reply), std::slice::from_ref(&m2), &c)).action, Action::Ignore(IgnoreReason::Outdated));
}

#[test]
fn spoofed_update_and_cancel_are_refused() {
    let m = weekly_meeting();
    let bob = created(only(process(&over_the_wire(&request(&m, false, &opts(t0())).unwrap()), &[], &ctx("bob@contoso.test", t0()))));
    let mut c = ctx("bob@contoso.test", t0() + Duration::days(1));
    c.sender = Some("mallory@evil.test".into());
    let cancel_msg = cancel(&m, &opts(t0() + Duration::days(1))).unwrap();
    assert_eq!(only(process(&over_the_wire(&cancel_msg), std::slice::from_ref(&bob), &c)).action, Action::Ignore(IgnoreReason::Unauthorized));
    c.sender = Some("ALICE@contoso.test".into());
    assert!(matches!(only(process(&over_the_wire(&cancel_msg), &[bob], &c)).action, Action::Replace { .. }));
}

#[test]
fn cancel_whole_series_and_single_occurrence() {
    let m = weekly_meeting();
    let bob = created(only(process(&over_the_wire(&request(&m, false, &opts(t0())).unwrap()), &[], &ctx("bob@contoso.test", t0()))));
    let t1 = t0() + Duration::days(2);

    // One occurrence (Dec 14).
    let one = cancel_occurrence(&m, utc(2026, 12, 14, 8, 0), &opts(t1)).unwrap();
    assert_eq!(one.subject, "Canceled: Weekly sync");
    assert_eq!(one.class, MeetingMessageClass::Canceled);
    let text = one.calendar.to_text();
    assert!(text.contains("RECURRENCE-ID;TZID=Europe/Berlin:20261214T090000"), "{text}");
    assert!(text.contains("STATUS:CANCELLED"));
    assert!(text.contains("SEQUENCE:1"));
    let b1 = replaced(only(process(&over_the_wire(&one), std::slice::from_ref(&bob), &ctx("bob@contoso.test", t1))));
    assert_eq!(b1.deleted_occurrences, vec![utc(2026, 12, 14, 8, 0)]);
    assert!(!b1.is_cancelled);
    let occ = expand(&b1, utc(2026, 12, 1, 0, 0), utc(2027, 1, 1, 0, 0));
    assert_eq!(occ.len(), 3, "Dec 7, 21, 28 remain: {occ:?}");
    // An occurrence the series does not have is refused.
    let bogus = cancel_occurrence(&m, utc(2026, 12, 14, 8, 0), &opts(t1)).unwrap();
    let mut bad = bogus.calendar.clone();
    bad.events[0].recurrence_id = Some(ex_cal::ical::DateValue::Date(chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap()));
    let o = only(process(&bad, std::slice::from_ref(&bob), &ctx("bob@contoso.test", t1)));
    assert_eq!(o.action, Action::Ignore(IgnoreReason::NoSuchOccurrence));

    // Whole series.
    let all = cancel(&m, &opts(t1)).unwrap();
    assert!(all.calendar.to_text().contains("STATUS:CANCELLED"));
    let b2 = replaced(only(process(&over_the_wire(&all), std::slice::from_ref(&bob), &ctx("bob@contoso.test", t1))));
    assert!(b2.is_cancelled);
    assert_eq!(b2.busy, BusyStatus::Free);
    assert_eq!(b2.sequence, 1);
    // Resource mailboxes delete instead.
    let mut rc = ctx("room1@contoso.test", t1);
    rc.remove_cancelled = true;
    assert!(matches!(only(process(&over_the_wire(&all), std::slice::from_ref(&bob), &rc)).action, Action::Delete { index: 0 }));
    // No matching item.
    assert_eq!(only(process(&over_the_wire(&all), &[], &ctx("bob@contoso.test", t1))).action, Action::Ignore(IgnoreReason::NoMatchingItem));
    // Cancel is stale when the stored item is newer.
    let mut newer = bob.clone();
    newer.sequence = 5;
    assert_eq!(only(process(&over_the_wire(&all), &[newer], &ctx("bob@contoso.test", t1))).action, Action::Ignore(IgnoreReason::Stale));
    // A cancelled meeting that is updated again (uncancelled) is critical.
    let mut m_new = m.clone();
    m_new.sequence = 2;
    m_new.dtstamp = Some(t1 + Duration::days(1));
    let o = only(process(&over_the_wire(&request(&m_new, true, &opts(t1 + Duration::days(1))).unwrap()), &[b2], &ctx("bob@contoso.test", t1 + Duration::days(1))));
    assert!(o.critical);
    assert!(!replaced(o).is_cancelled);
}

#[test]
fn per_occurrence_request_and_reply() {
    let mut m = weekly_meeting();
    let bob = created(only(process(&over_the_wire(&request(&m, false, &opts(t0())).unwrap()), &[], &ctx("bob@contoso.test", t0()))));
    // Organizer moves the Dec 14 occurrence.
    let t1 = t0() + Duration::days(1);
    m.exceptions.push(ex_pim::CalendarException {
        original_start: Some(utc(2026, 12, 14, 8, 0)),
        start: Some(utc(2026, 12, 15, 13, 0)),
        end: Some(utc(2026, 12, 15, 14, 0)),
        subject: "Weekly sync (moved)".into(),
        location: "Room 3".into(),
        ..Default::default()
    });
    m.sequence = 1;
    m.dtstamp = Some(t1);
    let msg = request_occurrence(&m, utc(2026, 12, 14, 8, 0), &opts(t1)).unwrap();
    assert_eq!(msg.calendar.events.len(), 1);
    assert!(msg.calendar.events[0].recurrence_id.is_some());
    // Instance id differs from the series id only by the date.
    assert_ne!(msg.props.global_object_id, msg.props.clean_global_object_id);
    let b1 = replaced(only(process(&over_the_wire(&msg), std::slice::from_ref(&bob), &ctx("bob@contoso.test", t1))));
    assert_eq!(b1.exceptions.len(), 1);
    assert_eq!(b1.exceptions[0].start, Some(utc(2026, 12, 15, 13, 0)));
    assert_eq!(b1.exceptions[0].subject, "Weekly sync (moved)");
    assert_eq!(b1.recurrence, bob.recurrence);
    let starts: Vec<_> = expand(&b1, utc(2026, 12, 1, 0, 0), utc(2026, 12, 20, 0, 0)).iter().map(|o| o.start).collect();
    assert_eq!(starts, vec![utc(2026, 12, 7, 8, 0), utc(2026, 12, 15, 13, 0)]);

    // Bob declines only that occurrence.
    let r = respond_occurrence(&b1, utc(2026, 12, 14, 8, 0), "bob@contoso.test", ResponseStatus::Declined, None, &opts(t1)).unwrap();
    let reply = r.reply.unwrap();
    assert!(reply.calendar.to_text().contains("RECURRENCE-ID"));
    assert_eq!(r.item.my_response, b1.my_response, "the series answer is unchanged");
    let mut c = ctx("alice@contoso.test", t1);
    c.sender = Some("bob@contoso.test".into());
    let org = replaced(only(process(&over_the_wire(&reply), &[m.clone()], &c)));
    let ex = &org.exceptions[0];
    assert_eq!(ex.attendees.iter().find(|a| a.email == "bob@contoso.test").unwrap().response, ResponseStatus::Declined);
    assert_eq!(org.attendees[0].response, ResponseStatus::NotResponded, "series response untouched");
    // An ordinary occurrence gets an exception on first reply.
    let r = respond_occurrence(&b1, utc(2026, 12, 21, 8, 0), "bob@contoso.test", ResponseStatus::Tentative, None, &opts(t1)).unwrap();
    assert_eq!(r.item.exceptions.len(), 2);
    let x = r.item.exceptions.iter().find(|x| x.original_start == Some(utc(2026, 12, 21, 8, 0))).unwrap();
    assert_eq!((x.reply_time, x.created, x.modified), (Some(t1), Some(t1), Some(t1)));
    assert_eq!(r.item.reply_time, b1.reply_time);
    assert_eq!(org.exceptions[0].reply_time, None);
    assert!(org.exceptions[0].modified.is_some());
    let whole = respond(&b1, "bob@contoso.test", ResponseStatus::Accepted, None, &opts(t1)).unwrap();
    assert_eq!(whole.item.reply_time, Some(t1));
}

#[test]
fn counter_proposal_flow() {
    let m = weekly_meeting();
    let t1 = t0() + Duration::hours(3);
    let c = counter(&m, "bob@contoso.test", ResponseStatus::Tentative, utc(2026, 12, 7, 12, 0), utc(2026, 12, 7, 13, 0), Some("Lunch is better"), &opts(t1)).unwrap();
    assert_eq!(c.method, Method::Counter);
    assert!(c.props.counter_proposal);
    assert_eq!(c.subject, "New Time Proposed: Weekly sync");
    let mut pc = ctx("alice@contoso.test", t1);
    pc.sender = Some("bob@contoso.test".into());
    let org = replaced(only(process(&over_the_wire(&c), std::slice::from_ref(&m), &pc)));
    let d = org.attendee_details.iter().find(|d| d.email == "bob@contoso.test").unwrap();
    assert_eq!(d.proposed_start, Some(utc(2026, 12, 7, 12, 0)));
    assert_eq!(d.proposed_end, Some(utc(2026, 12, 7, 13, 0)));
    assert_eq!(d.comment.as_deref(), Some("Lunch is better"));
    assert_eq!(org.start, m.start, "the meeting itself is unchanged");
    // The proposal is a tentative response of Bob.
    assert_eq!(c.class, MeetingMessageClass::ResponseTentative);
    assert_eq!(org.attendees.iter().find(|a| a.email == "bob@contoso.test").unwrap().response, ResponseStatus::Tentative);
    assert_eq!(d.reply_time, Some(t1));
    // The organizer declines the proposal.
    let dc = decline_counter(&org, "bob@contoso.test", Some("Sorry"), &opts(t1)).unwrap();
    assert_eq!(dc.method, Method::DeclineCounter);
    assert_eq!(dc.to, vec!["bob@contoso.test"]);
    assert!(dc.calendar.to_text().contains("METHOD:DECLINECOUNTER"));
    assert_eq!(only(process(&over_the_wire(&dc), &[], &ctx("bob@contoso.test", t1))).action, Action::Ignore(IgnoreReason::Informational));
    // Not allowed when the organizer disallows proposals.
    let mut no = m.clone();
    no.allow_new_time_proposal = Some(false);
    assert!(counter(&no, "bob@contoso.test", ResponseStatus::Tentative, utc(2026, 12, 7, 12, 0), utc(2026, 12, 7, 13, 0), None, &opts(t1)).is_err());
    // A proposal from a non-attendee is added as an optional attendee (MeetingResponse.FindOrAddAttendee).
    let c2 = counter(&m, "mallory@evil.test", ResponseStatus::Tentative, utc(2026, 12, 7, 12, 0), utc(2026, 12, 7, 13, 0), None, &opts(t1)).unwrap();
    let mut pc2 = pc.clone();
    pc2.sender = Some("mallory@evil.test".into());
    let Action::Replace { item: org2, .. } = only(process(&over_the_wire(&c2), &[m], &pc2)).action else { panic!("expected a replaced item") };
    let ma = org2.attendees.iter().find(|a| a.email == "mallory@evil.test").unwrap();
    assert_eq!((ma.kind, ma.response), (AttendeeKind::Optional, ResponseStatus::Tentative));
    let md = org2.attendee_details.iter().find(|d| d.email == "mallory@evil.test").unwrap();
    assert_eq!(md.proposed_start, Some(utc(2026, 12, 7, 12, 0)));
}

#[test]
fn unknown_responders_and_delegation() {
    let m = weekly_meeting();
    let mut forwarded = m.clone();
    forwarded.attendees.push(att("dora@contoso.test", AttendeeKind::Required));
    let reply = respond(&forwarded, "dora@contoso.test", ResponseStatus::Accepted, None, &opts(t0() + Duration::hours(1))).unwrap().reply.unwrap();
    let mut c = ctx("alice@contoso.test", t0() + Duration::hours(1));
    c.sender = Some("dora@contoso.test".into());
    let org = replaced(only(process(&over_the_wire(&reply), std::slice::from_ref(&m), &c)));
    let dora = org.attendees.iter().find(|a| a.email == "dora@contoso.test").unwrap();
    assert_eq!((dora.kind, dora.response), (AttendeeKind::Optional, ResponseStatus::Accepted));
    c.add_unknown_responders = false;
    assert_eq!(only(process(&over_the_wire(&reply), std::slice::from_ref(&m), &c)).action, Action::Ignore(IgnoreReason::UnknownAttendee));

    // Delegation: Bob declines the invitation by delegating to Erin.
    let text = "BEGIN:VCALENDAR\r\nMETHOD:REPLY\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:UIDX\r\nDTSTAMP:20261202T090000Z\r\nSEQUENCE:0\r\nATTENDEE;PARTSTAT=DELEGATED;DELEGATED-TO=\"mailto:erin@contoso.test\":mailto:bob@contoso.test\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n".replace("UIDX", &m.uid);
    let mut c = ctx("alice@contoso.test", t0() + Duration::days(1));
    c.sender = Some("bob@contoso.test".into());
    let org = replaced(only(process(&Calendar::parse(&text).unwrap(), &[m], &c)));
    let erin = org.attendees.iter().find(|a| a.email == "erin@contoso.test").unwrap();
    assert_eq!(erin.response, ResponseStatus::NotResponded);
    let d = org.attendee_details.iter().find(|d| d.email == "erin@contoso.test").unwrap();
    assert_eq!(d.delegated_from, vec!["bob@contoso.test"]);
}

#[test]
fn refresh_and_publish_and_unsupported() {
    let m = weekly_meeting();
    let text = format!("BEGIN:VCALENDAR\r\nMETHOD:REFRESH\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{}\r\nDTSTAMP:20261202T090000Z\r\nATTENDEE:mailto:bob@contoso.test\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n", m.uid);
    let o = only(process(&Calendar::parse(&text).unwrap(), std::slice::from_ref(&m), &ctx("alice@contoso.test", t0())));
    assert_eq!(o.action, Action::Resend { index: 0, to: "bob@contoso.test".into() });
    let text = "BEGIN:VCALENDAR\r\nMETHOD:PUBLISH\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:pub-1\r\nDTSTAMP:20261202T090000Z\r\nDTSTART:20261224T100000Z\r\nDTEND:20261224T110000Z\r\nSUMMARY:Holiday\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let c = created(only(process(&Calendar::parse(text).unwrap(), &[], &ctx("bob@contoso.test", t0()))));
    assert!(!c.is_meeting && c.subject == "Holiday");
    let text = "BEGIN:VCALENDAR\r\nMETHOD:ADD\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    assert!(matches!(only(process(&Calendar::parse(text).unwrap(), &[], &ctx("bob@contoso.test", t0()))).action, Action::Ignore(IgnoreReason::UnsupportedMethod(_))));
    assert_eq!(only(process(&Calendar::parse("BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n").unwrap(), &[], &ctx("bob@contoso.test", t0()))).action, Action::Ignore(IgnoreReason::Empty));
}

#[test]
fn real_world_invitations_are_processed() {
    let fx = |n: &str| std::fs::read_to_string(format!("{}/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    // Gmail invitation to Bob: tentative item, organizer's UID kept.
    let c = created(only(process(&Calendar::parse(&fx("gmail_request.ics")).unwrap(), &[], &ctx("bob@contoso.test", t0()))));
    assert_eq!(c.uid, "7h2q9k3b1v0m4x8z5n6c@google.com");
    assert_eq!(c.busy, BusyStatus::Tentative);
    assert_eq!(c.my_response, Some(ResponseStatus::NotResponded));
    assert_eq!(c.attendees.iter().find(|a| a.email == "bob@contoso.test").unwrap().response, ResponseStatus::NotResponded);
    // He accepts: the REPLY keeps Google's UID and goes to Carol.
    let r = respond(&c, "bob@contoso.test", ResponseStatus::Accepted, None, &opts(t0())).unwrap().reply.unwrap();
    let text = r.calendar.to_text();
    assert!(text.contains("UID:7h2q9k3b1v0m4x8z5n6c@google.com"));
    assert_eq!(r.to, vec!["carol@gmail.test"]);
    assert!(text.contains("PARTSTAT=ACCEPTED"));
    // Outlook weekly series, then the cancellation of one occurrence.
    let series = created(only(process(&Calendar::parse(&fx("outlook_request_weekly.ics")).unwrap(), &[], &ctx("bob@contoso.test", t0()))));
    assert_eq!(series.busy, BusyStatus::Tentative);
    assert_eq!(series.extra["intended_busy"], "BUSY");
    let mut c = ctx("bob@contoso.test", utc(2026, 12, 8, 9, 0));
    c.sender = Some("alice@contoso.test".into());
    let updated = replaced(only(process(&Calendar::parse(&fx("outlook_exception_and_cancel.ics")).unwrap(), &[series], &c)));
    assert_eq!(updated.deleted_occurrences, vec![utc(2026, 12, 14, 8, 0)]);
    assert_eq!(updated.sequence, 1);
    // Apple and Thunderbird invitations create items as well.
    for n in ["apple_request.ics", "thunderbird_request.ics"] {
        let c = created(only(process(&Calendar::parse(&fx(n)).unwrap(), &[], &ctx("bob@contoso.test", t0()))));
        assert!(c.is_received && c.is_meeting, "{n}");
    }
}

#[test]
fn version_ordering() {
    use std::cmp::Ordering::*;
    let a = Some(utc(2026, 12, 1, 0, 0));
    let b = Some(utc(2026, 12, 2, 0, 0));
    assert_eq!(compare_versions((1, a), (0, b)), Greater);
    assert_eq!(compare_versions((0, b), (1, a)), Less);
    assert_eq!(compare_versions((1, b), (1, a)), Greater);
    assert_eq!(compare_versions((1, a), (1, b)), Less);
    assert_eq!(compare_versions((1, a), (1, a)), Equal);
    // A message without a change time is newer, an item without one is equal.
    assert_eq!(compare_versions((1, None), (1, a)), Greater);
    assert_eq!(compare_versions((1, a), (1, None)), Equal);
    let a1 = Some(utc(2026, 12, 1, 0, 0) + Duration::seconds(1));
    let a2 = Some(utc(2026, 12, 1, 0, 0) + Duration::seconds(2));
    assert_eq!(compare_versions((1, a1), (1, a)), Equal);
    assert_eq!(compare_versions((1, a2), (1, a)), Greater);
}

#[test]
fn message_classes_and_props() {
    for (c, n) in [(MeetingMessageClass::Request, "IPM.Schedule.Meeting.Request"), (MeetingMessageClass::Canceled, "IPM.Schedule.Meeting.Canceled"), (MeetingMessageClass::ResponsePositive, "IPM.Schedule.Meeting.Resp.Pos"), (MeetingMessageClass::ResponseNegative, "IPM.Schedule.Meeting.Resp.Neg"), (MeetingMessageClass::ResponseTentative, "IPM.Schedule.Meeting.Resp.Tent")] {
        assert_eq!(c.class_name(), n);
        assert_eq!(MeetingMessageClass::from_class_name(n), Some(c));
        assert_eq!(MeetingMessageClass::from_class_name(&format!("{n}.Custom")), Some(c));
    }
    assert_eq!(MeetingMessageClass::from_class_name("IPM.Note"), None);
    assert_eq!(MeetingMessageClass::from_class_name("IPM.Schedule.Meeting.Requestx"), None);
    assert_eq!(MeetingMessageClass::for_message(&Method::Reply, Some("DECLINED")), Some(MeetingMessageClass::ResponseNegative));
    assert_eq!(MeetingMessageClass::for_message(&Method::Reply, Some("TENTATIVE")), Some(MeetingMessageClass::ResponseTentative));
    let m = weekly_meeting();
    let msg = request(&m, false, &opts(t0())).unwrap();
    let p = &msg.props;
    assert_eq!(p.start_whole, m.start);
    assert!(p.is_recurring);
    assert_eq!(p.location, "Room 1");
    assert_eq!(p.appointment_sequence_time, Some(t0()));
    let g = ex_cal::goid::GlobalObjectId::from_base64(&p.global_object_id).unwrap();
    assert_eq!(g.uid(), m.uid);
    assert_eq!(p.global_object_id, p.clean_global_object_id);
}

#[test]
fn organizer_bookkeeping() {
    let m = weekly_meeting();
    assert!(m.meeting_request_sent && m.is_meeting && !m.is_received);
    assert_eq!(m.my_response, Some(ResponseStatus::Organizer));
    assert!(m.attendees.iter().all(|a| a.response == ResponseStatus::NotResponded));
    assert!(request(&CalendarItem { subject: "x".into(), ..Default::default() }, false, &opts(t0())).is_err());
    let mut no_att = m.clone();
    no_att.attendees.clear();
    assert!(request(&no_att, false, &opts(t0())).is_err());
    // Critical change test.
    let mut e = m.clone();
    e.subject = "renamed".into();
    assert!(!is_critical_change(&m, &e));
    e.end = Some(utc(2026, 12, 7, 9, 30));
    assert!(is_critical_change(&m, &e));
    // Every send of a sent meeting raises the sequence and resets the responses.
    let mut answered = m.clone();
    answered.attendees[0].response = ResponseStatus::Accepted;
    let mut e = answered.clone();
    e.subject = "renamed".into();
    let u = prepare_update(&answered, e, t0() + Duration::days(1));
    assert_eq!(u.attendees[0].response, ResponseStatus::NotResponded);
    assert_eq!(u.sequence, 1);
    assert_eq!(u.dtstamp, Some(t0() + Duration::days(1)));
}

#[test]
fn room_booking_with_the_engine() {
    // Room mailbox: existing booking Monday 09:00-10:00 Berlin on Dec 14 and Dec 28.
    let room_calendar: Vec<CalendarItem> = [utc(2026, 12, 14, 8, 0), utc(2026, 12, 28, 8, 0)]
        .into_iter()
        .enumerate()
        .map(|(i, s)| CalendarItem { uid: format!("b{i}"), subject: "Booked".into(), start: Some(s), end: Some(s + Duration::hours(1)), busy: BusyStatus::Busy, ..Default::default() })
        .collect();
    let m = weekly_meeting(); // 10 Mondays from Dec 7, room1 is a resource attendee
    let req = over_the_wire(&request(&m, false, &opts(t0())).unwrap());
    let mut c = ctx("room1@contoso.test", t0());
    c.tentative_on_request = false;
    let item = created(only(process(&req, &[], &c)));
    let report = check_conflicts(&item, &room_calendar, &ConflictOptions::default());
    assert_eq!((report.checked, report.conflict_count()), (10, 2));
    let now = t0();
    // Default policy: any conflict declines.
    let policy = BookingPolicy::default();
    let d = policy.evaluate(&item, &report, now);
    assert!(matches!(d, Decision::Decline(_)));
    let r = respond(&item, "room1@contoso.test", ResponseStatus::Declined, Some("The room is booked on 14 and 28 December"), &opts(now)).unwrap();
    assert!(r.remove_item);
    assert_eq!(r.reply.as_ref().unwrap().to, vec!["alice@contoso.test"]);
    // Policy allowing 2 conflicting occurrences and 20 percent: accepted.
    let lenient = BookingPolicy { maximum_conflict_instances: 2, conflict_percentage_allowed: 20, ..Default::default() };
    assert_eq!(lenient.evaluate(&item, &report, now), Decision::Accept);
    let r = respond(&item, "room1@contoso.test", ResponseStatus::Accepted, None, &opts(now)).unwrap();
    assert_eq!(r.item.busy, BusyStatus::Busy);
    // A later request from the same organizer for a free time is accepted by default policy.
    let mut other = m.clone();
    other.uid.clear();
    other.global_object_id = None;
    let other = prepare_new(CalendarItem { start: Some(utc(2026, 12, 7, 12, 0)), end: Some(utc(2026, 12, 7, 13, 0)), recurrence: None, ..other }, alice(), t0());
    let rep = check_conflicts(&other, &room_calendar, &ConflictOptions::default());
    assert_eq!(policy.evaluate(&other, &rep, now), Decision::Accept);
}

// CalendarItemBase.InitializeMeetingResponse sets `AttendeeCriticalChangeTime` to now (the DTSTAMP of the reply).
#[test]
fn importance_goes_to_requests_and_cancellations_not_to_replies() {
    use ex_cal::imip::{MimeOptions, build};
    use ex_pim::Importance;
    let mut m = weekly_meeting();
    m.importance = Importance::High;
    let req = request(&m, false, &opts(t0())).unwrap();
    assert_eq!(req.props.importance, Importance::High);
    assert!(req.calendar.to_text().contains("PRIORITY:1\r\n"));
    assert!(build(&req, &MimeOptions::new(t0())).unwrap().contains("Importance: high\r\n"));
    let cancel = cancel(&m, &opts(t0())).unwrap();
    assert_eq!(cancel.props.importance, Importance::High);
    // The attendee's copy keeps it; the reply does not carry it and is stamped with the response time.
    let bob = created(only(process(&over_the_wire(&req), &[], &ctx("bob@contoso.test", t0()))));
    assert_eq!(bob.importance, Importance::High);
    let t1 = t0() + Duration::hours(2);
    let reply = respond(&bob, "bob@contoso.test", ResponseStatus::Accepted, None, &opts(t1)).unwrap().reply.unwrap();
    assert_eq!(reply.props.importance, Importance::Normal);
    let text = reply.calendar.to_text();
    assert!(text.contains("PRIORITY:5\r\n"), "{text}");
    assert!(text.contains(&format!("DTSTAMP:{}\r\n", t1.format("%Y%m%dT%H%M%SZ"))), "{text}");
    assert!(!build(&reply, &MimeOptions::new(t1)).unwrap().contains("Importance:"));
}

/// A proposal that goes with a decline: METHOD:COUNTER with PARTSTAT=DECLINED, a Resp.Neg; the organizer records the
/// decline and the proposal, and a later plain answer resets the proposal.
#[test]
fn counter_with_decline_and_reset_by_a_later_reply() {
    let m = weekly_meeting();
    let t1 = t0() + Duration::hours(3);
    let c = counter(&m, "bob@contoso.test", ResponseStatus::Declined, utc(2026, 12, 7, 12, 0), utc(2026, 12, 7, 13, 0), None, &opts(t1)).unwrap();
    assert_eq!(c.class, MeetingMessageClass::ResponseNegative);
    assert_eq!((c.props.response_status, c.props.counter_proposal), (Some(4), true));
    assert!(c.calendar.to_text().contains("PARTSTAT=DECLINED"));
    let mut pc = ctx("alice@contoso.test", t1);
    pc.sender = Some("bob@contoso.test".into());
    let out = only(process(&over_the_wire(&c), std::slice::from_ref(&m), &pc));
    let msg = out.message.clone().unwrap();
    assert_eq!((msg.message_class, msg.response_status, msg.counter_proposal), ("IPM.Schedule.Meeting.Resp.Neg", Some(4), true));
    assert_eq!((msg.start_whole, msg.proposed_start), (m.start, Some(utc(2026, 12, 7, 12, 0))));
    let org = replaced(out);
    assert_eq!(org.attendees.iter().find(|a| a.email == "bob@contoso.test").unwrap().response, ResponseStatus::Declined);
    let d = org.attendee_details.iter().find(|d| d.email == "bob@contoso.test").unwrap();
    assert_eq!((d.proposed_start, d.proposed_end), (Some(utc(2026, 12, 7, 12, 0)), Some(utc(2026, 12, 7, 13, 0))));
    assert_eq!((org.start, org.end, org.sequence), (m.start, m.end, m.sequence));
    // Carl is untouched.
    assert_eq!(org.attendees.iter().find(|a| a.email == "carl@contoso.test").unwrap().response, ResponseStatus::NotResponded);
    // A later accept without a proposal: accepted, the proposal is gone.
    let t2 = t1 + Duration::hours(1);
    let r = respond(&m, "bob@contoso.test", ResponseStatus::Accepted, None, &opts(t2)).unwrap().reply.unwrap();
    let mut pc2 = ctx("alice@contoso.test", t2);
    pc2.sender = Some("bob@contoso.test".into());
    let org2 = replaced(only(process(&over_the_wire(&r), std::slice::from_ref(&org), &pc2)));
    assert_eq!(org2.attendees.iter().find(|a| a.email == "bob@contoso.test").unwrap().response, ResponseStatus::Accepted);
    let d = org2.attendee_details.iter().find(|d| d.email == "bob@contoso.test").unwrap();
    assert_eq!((d.proposed_start, d.proposed_end), (None, None));
}

/// A COUNTER of NEEDS-ACTION (a client that proposes without answering) is a tentative response.
#[test]
fn counter_without_an_answer_is_tentative() {
    let m = weekly_meeting();
    let t1 = t0() + Duration::hours(3);
    let c = counter(&m, "bob@contoso.test", ResponseStatus::Tentative, utc(2026, 12, 7, 12, 0), utc(2026, 12, 7, 13, 0), None, &opts(t1)).unwrap();
    let text = c.calendar.to_text().replace("PARTSTAT=TENTATIVE", "PARTSTAT=NEEDS-ACTION");
    assert!(text.contains("PARTSTAT=NEEDS-ACTION"));
    let mut pc = ctx("alice@contoso.test", t1);
    pc.sender = Some("bob@contoso.test".into());
    let out = only(process(&Calendar::parse(&text).unwrap(), std::slice::from_ref(&m), &pc));
    assert_eq!(out.message.as_ref().map(|p| (p.message_class, p.response_status)), Some(("IPM.Schedule.Meeting.Resp.Tent", Some(2))));
    let org = replaced(out);
    assert_eq!(org.attendees.iter().find(|a| a.email == "bob@contoso.test").unwrap().response, ResponseStatus::Tentative);
}
