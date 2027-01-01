//! Meeting messages submitted the way Outlook does it: the organizer's request, update and cancellation, the
//! attendee's answers, and a calendar item sent with attendees.

use crate::named_defs as nd;
use crate::props::{PropTag, PropValue};
use crate::ptags as t;
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::{Env, env};
use crate::ids::fid_for_folder_row;
use crate::wire::{Reader, Writer};
use chrono::Duration;
use ex_assist::meeting::info_of;
use ex_cal::goid::GlobalObjectId;
use ex_pim::{CalendarItem, ResponseStatus};
use ex_store::FolderRole;

/// Property tags of named properties, resolved like Outlook does.
async fn named(ol: &mut Ol<'_>, defs: &[&crate::named::NamedDef]) -> Vec<PropTag> {
    let mut w = Writer::new();
    hdr(&mut w, id::GET_PROPERTY_IDS_FROM_NAMES, 0, None);
    w.u8(0x02).u16(defs.len() as u16);
    for d in defs {
        w.u8(0).guid(&d.set).u32(lid_of(d));
    }
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTY_IDS_FROM_NAMES);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    assert_eq!(b.u16().unwrap() as usize, defs.len());
    defs.iter().map(|d| PropTag::new(b.u16().unwrap(), d.ptype)).collect()
}

/// Creates a message in `folder` with `props` and `recipients`, saves and submits it.
async fn send(ol: &mut Ol<'_>, folder: i64, props: Vec<(PropTag, PropValue)>, recipients: &[(u32, u8, &str, &str)]) -> u32 {
    let mut req = create_message(0, 1, fid_for_folder_row(folder));
    req.extend(set_props(1, &props));
    req.extend(modify_recipients(1, recipients));
    req.extend(save_changes(1, 1));
    req.extend(simple(id::SUBMIT_MESSAGE, 1, &[0]));
    let out = ol.exec(req).await;
    let pos = out.windows(2).position(|w| w[0] == id::SUBMIT_MESSAGE).expect("SubmitMessage response");
    u32::from_le_bytes(out[pos + 2..pos + 6].try_into().unwrap())
}

async fn wait_for<F: Fn(&[ex_store::Item]) -> bool>(e: &Env, acct: i64, folder: i64, ok: F) -> Vec<ex_store::Item> {
    let mut got = Vec::new();
    for _ in 0..60 {
        got = e.state.store.items(acct, folder).await.unwrap();
        if ok(&got) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    got
}

async fn calendar_of(e: &Env, acct: i64) -> Vec<CalendarItem> {
    let cal = e.state.store.folder_by_role(acct, FolderRole::Calendar).await.unwrap().id;
    e.state.store.items(acct, cal).await.unwrap().iter().filter(|i| i.item_class.starts_with("IPM.Appointment")).map(|i| CalendarItem::from_props(&i.props)).collect()
}

fn goid_bytes() -> Vec<u8> {
    GlobalObjectId::from_uid("outlook-test-meeting@mapi.test").to_bytes()
}

#[tokio::test]
async fn organizer_request_cancel_and_the_attendees_answer() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let tags = named(&mut ol, &[&nd::LID_GLOBAL_OBJECT_ID, &nd::LID_CLEAN_GLOBAL_OBJECT_ID, &nd::LID_APPOINTMENT_START_WHOLE, &nd::LID_APPOINTMENT_END_WHOLE, &nd::LID_LOCATION]).await;
    let start = delivery(2031, 5, 6);
    let end = start + Duration::hours(1);
    let goid = goid_bytes();
    let props = |class: &str, subject: &str| {
        vec![
            (t::MESSAGE_CLASS, PropValue::Unicode(class.into())),
            (t::SUBJECT, PropValue::Unicode(subject.into())),
            (t::BODY, PropValue::Unicode("Agenda".into())),
            (tags[0], PropValue::Binary(goid.clone())),
            (tags[1], PropValue::Binary(goid.clone())),
            (tags[2], PropValue::SysTime(crate::pv::filetime(start))),
            (tags[3], PropValue::SysTime(crate::pv::filetime(end))),
            (tags[4], PropValue::Unicode("Room 4".into())),
        ]
    };

    // Alice sends the request: Bob gets an iTIP request (processed into his calendar), Alice's calendar item is
    // the organizer's meeting, the submitted message is in Sent Items.
    let rc = send(&mut ol, drafts, props("IPM.Schedule.Meeting.Request", "Planning"), &[(0, 1, "Bob", BOB)]).await;
    assert_eq!(rc, 0, "SubmitMessage");
    let bob_cal = e.state.store.folder_by_role(bob, FolderRole::Calendar).await.unwrap().id;
    let got = wait_for(&e, bob, bob_cal, |i| !i.is_empty()).await;
    assert_eq!(got.len(), 1, "the Calendar Attendant put the tentative meeting in Bob's calendar");
    let theirs = CalendarItem::from_props(&got[0].props);
    assert_eq!(theirs.subject, "Planning");
    assert_eq!(theirs.start, Some(start));
    assert_eq!(theirs.location, "Room 4");
    let mine = calendar_of(&e, alice).await;
    assert_eq!(mine.len(), 1, "organizer's calendar item");
    assert!(mine[0].is_meeting && mine[0].meeting_request_sent);
    assert_eq!(mine[0].attendees.len(), 1);
    assert_eq!(mine[0].attendees[0].email, BOB);
    assert_eq!(mine[0].attendees[0].response, ResponseStatus::NotResponded);
    assert_eq!(mine[0].sequence, 0);
    let sent = e.state.store.folder_by_role(alice, FolderRole::SentItems).await.unwrap().id;
    let in_sent = e.state.store.items(alice, sent).await.unwrap();
    assert_eq!(in_sent.len(), 1);
    assert_eq!(in_sent[0].item_class, "IPM.Schedule.Meeting.Request");
    assert_eq!(info_of(&in_sent[0]).unwrap().meeting_type, 1);
    let bob_inbox = inbox_row(&e, bob).await;
    let inbox = wait_for(&e, bob, bob_inbox, |i| !i.is_empty()).await;
    assert!(inbox.iter().any(|i| i.item_class.starts_with("IPM.Schedule.Meeting.Request")), "request in Bob's Inbox: {:?}", inbox.iter().map(|i| &i.item_class).collect::<Vec<_>>());

    // Delivery names the mailbox as who received it and whom it was received for (MapiMessage.SetReceivedByProps).
    let request = inbox.iter().find(|i| i.item_class.starts_with("IPM.Schedule.Meeting.Request")).unwrap();
    let mut bol = Ol::start(&e, BOB).await;
    let tags = [0x003F, 0x0043].map(|id| PropTag::new(id, crate::props::pt::BINARY));
    let text = [0x0075, 0x0076, 0x0077, 0x0078, 0x5D07, 0x5D08].map(|id| PropTag::new(id, crate::props::pt::UNICODE));
    let cols: Vec<PropTag> = tags.into_iter().chain(text).collect();
    let dn = ex_core::ids::legacy_dn(BOB).to_ascii_uppercase();
    let got = columns(&mut bol, bob_inbox, &request.item_class, &cols).await;
    let entry = Some(PropValue::Binary(ex_rules::ids::address_book_entry_id(&dn)));
    let s = |v: &str| Some(PropValue::Unicode(v.into()));
    assert_eq!(got, [entry.clone(), entry, s("EX"), s(&dn), s("EX"), s(&dn), s(BOB), s(BOB)]);

    // Bob accepts from the answer reaches Alice and updates her tracking.
    let bob_drafts = e.state.store.folder_by_role(bob, FolderRole::Drafts).await.unwrap().id;
    let btags = named(&mut bol, &[&nd::LID_GLOBAL_OBJECT_ID, &nd::LID_CLEAN_GLOBAL_OBJECT_ID]).await;
    let rc = send(
        &mut bol,
        bob_drafts,
        vec![
            (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Schedule.Meeting.Resp.Pos".into())),
            (t::SUBJECT, PropValue::Unicode("Accepted: Planning".into())),
            (btags[0], PropValue::Binary(goid.clone())),
            (btags[1], PropValue::Binary(goid.clone())),
            // Outlook writes the comment of an answer as HTML only.
            (PropTag::new(0x1013, crate::props::pt::BINARY), PropValue::Binary(b"<html><head><style>p{}</style></head><body><p>Happy to join</p></body></html>".to_vec())),
        ],
        &[(0, 1, "Alice Example", ALICE)],
    )
    .await;
    assert_eq!(rc, 0, "response submit");
    let alice_inbox = inbox_row(&e, alice).await;
    let got = wait_for(&e, alice, alice_inbox, |i| i.iter().any(|m| m.item_class.starts_with("IPM.Schedule.Meeting.Resp"))).await;
    let answer = got.iter().find(|m| m.item_class.starts_with("IPM.Schedule.Meeting.Resp")).expect("the answer in Alice's Inbox");
    let doc = crate::mimeview::MimeDoc::parse_as(&e.state.store.item_content(answer).await.unwrap(), &answer.item_class);
    assert!(doc.html.as_deref().unwrap_or_default().contains("Happy to join"), "{:?} {:?}", doc.html, doc.text);
    let mut tracked = Vec::new();
    for _ in 0..60 {
        tracked = calendar_of(&e, alice).await;
        if tracked[0].attendees[0].response == ResponseStatus::Accepted {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(tracked[0].attendees[0].response, ResponseStatus::Accepted, "Bob's answer is tracked");

    // Alice cancels: Bob's meeting is cancelled.
    let rc = send(&mut ol, drafts, props("IPM.Schedule.Meeting.Canceled", "Canceled: Planning"), &[(0, 1, "Bob", BOB)]).await;
    assert_eq!(rc, 0, "cancel submit");
    let mut cancelled = false;
    for _ in 0..60 {
        let items = e.state.store.items(bob, bob_cal).await.unwrap();
        cancelled = items.iter().any(|i| CalendarItem::from_props(&i.props).is_cancelled);
        if cancelled {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let inbox = e.state.store.items(bob, bob_inbox).await.unwrap();
    for i in inbox.iter().filter(|i| i.item_class.starts_with("IPM.Schedule.Meeting.Canceled")) {
        assert_eq!(i.subject, "Canceled: Planning", "one prefix");
    }
    assert!(cancelled || inbox.iter().any(|i| i.item_class.starts_with("IPM.Schedule.Meeting.Canceled")), "cancellation reached Bob");
}

#[tokio::test]
async fn a_calendar_item_with_attendees_is_sent_as_a_meeting() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let cal = e.state.store.folder_by_role(alice, FolderRole::Calendar).await.unwrap().id;
    let tags = named(&mut ol, &[&nd::LID_APPOINTMENT_START_WHOLE, &nd::LID_APPOINTMENT_END_WHOLE]).await;
    let start = delivery(2031, 6, 6);
    let rc = send(
        &mut ol,
        cal,
        vec![
            (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Appointment".into())),
            (t::SUBJECT, PropValue::Unicode("Offsite".into())),
            (tags[0], PropValue::SysTime(crate::pv::filetime(start))),
            (tags[1], PropValue::SysTime(crate::pv::filetime(start + Duration::hours(2)))),
        ],
        &[(0, 1, "Bob", BOB)],
    )
    .await;
    assert_eq!(rc, 0);
    let mine = calendar_of(&e, alice).await;
    assert_eq!(mine.len(), 1);
    assert!(mine[0].meeting_request_sent && mine[0].is_meeting);
    assert_eq!(mine[0].attendees.len(), 1);
    let bob_cal = e.state.store.folder_by_role(bob, FolderRole::Calendar).await.unwrap().id;
    let got = wait_for(&e, bob, bob_cal, |i| !i.is_empty()).await;
    assert_eq!(got.len(), 1);
    assert_eq!(CalendarItem::from_props(&got[0].props).subject, "Offsite");
    // No copy of the appointment in Sent Items: the item stays in the calendar.
    let sent = e.state.store.folder_by_role(alice, FolderRole::SentItems).await.unwrap().id;
    assert!(e.state.store.items(alice, sent).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_meeting_message_without_recipients_is_refused() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let rc = send(&mut ol, drafts, vec![(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Schedule.Meeting.Request".into())), (t::SUBJECT, PropValue::Unicode("x".into()))], &[]).await;
    assert_eq!(rc, 0x8004_0607);
}

// Series saved by
const RECUR_BLOB: &str = "043004300b2001000000c02100000200000000000000040000002120000009000000000000000000000000000000c0b95a0d20575d0d06300000093000001c0200007602000000000000000000000000";
const RECUR_TZ: &str = "020134000200170057002e0020004500750072006f007000650020005300740061006e0064006100720064002000540069006d006500010002013e00020001000100000001000000000000000000c4ffffff00000000c4ffffff00000a0000000500030000000000000000000300000005000200000000000000";

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn recurring_props(tags: &[PropTag]) -> Vec<(PropTag, PropValue)> {
    let start = chrono::NaiveDate::from_ymd_opt(2026, 12, 29).unwrap().and_hms_opt(8, 0, 0).unwrap().and_utc();
    vec![
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Appointment".into())),
        (t::SUBJECT, PropValue::Unicode("Standup".into())),
        (tags[0], PropValue::SysTime(crate::pv::filetime(start))),
        (tags[1], PropValue::SysTime(crate::pv::filetime(start + Duration::minutes(90)))),
        (tags[2], PropValue::Binary(unhex(RECUR_BLOB))),
        (tags[3], PropValue::Binary(unhex(RECUR_TZ))),
    ]
}

const RECUR_DEFS: [&crate::named::NamedDef; 4] = [&nd::LID_APPOINTMENT_START_WHOLE, &nd::LID_APPOINTMENT_END_WHOLE, &nd::LID_APPOINTMENT_RECUR, &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_RECUR];

#[tokio::test]
async fn a_recurring_appointment_saved_over_mapi_keeps_its_recurrence_and_attendees() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let cal = e.state.store.folder_by_role(alice, FolderRole::Calendar).await.unwrap().id;
    let tags = named(&mut ol, &RECUR_DEFS).await;
    let mut req = create_message(0, 1, fid_for_folder_row(cal));
    req.extend(set_props(1, &recurring_props(&tags)));
    req.extend(modify_recipients(1, &[(0, 1, "Bob", BOB), (1, 2, "Carol", "carol@example.test")]));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let mine = calendar_of(&e, alice).await;
    assert_eq!(mine.len(), 1);
    let r = mine[0].recurrence.as_ref().expect("recurrence stored in the model");
    assert_eq!(r.interval, 2);
    assert!(matches!(r.range, ex_pim::RecurrenceRange::Until { .. }));
    assert_eq!(mine[0].attendees.len(), 2);
    assert_eq!(mine[0].attendees[1].kind, ex_pim::AttendeeKind::Optional);
    assert!(!mine[0].meeting_request_sent, "saving does not send");
    // The item as Outlook reads it back: the blob and the properties derived from it.
    let items = e.state.store.items(alice, cal).await.unwrap();
    let names = crate::named::NamedMap::default();
    names.load(&e.state.store, alice).await;
    let named_props = crate::pim::to_props(&items[0].item_class, &items[0].subject, &items[0].props, &names);
    let blob_id = names.id_of(&nd::LID_APPOINTMENT_RECUR).unwrap();
    assert_eq!(named_props.get(&blob_id), Some(&PropValue::Binary(unhex(RECUR_BLOB))));
}

#[tokio::test]
async fn a_recurring_meeting_is_sent_with_its_recurrence() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let cal = e.state.store.folder_by_role(alice, FolderRole::Calendar).await.unwrap().id;
    let tags = named(&mut ol, &RECUR_DEFS).await;
    let rc = send(&mut ol, cal, recurring_props(&tags), &[(0, 1, "Bob", BOB)]).await;
    assert_eq!(rc, 0);
    let bob_cal = e.state.store.folder_by_role(bob, FolderRole::Calendar).await.unwrap().id;
    let got = wait_for(&e, bob, bob_cal, |i| !i.is_empty()).await;
    assert_eq!(got.len(), 1);
    let c = CalendarItem::from_props(&got[0].props);
    assert_eq!(c.recurrence.as_ref().map(|r| r.interval), Some(2));
}

#[tokio::test]
async fn importance_and_critical_change_times_map_to_the_model_and_travel_with_the_meeting() {
    use crate::ptags as t;
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let cal = e.state.store.folder_by_role(alice, FolderRole::Calendar).await.unwrap().id;
    let defs: [&crate::named::NamedDef; 6] = [&nd::LID_APPOINTMENT_START_WHOLE, &nd::LID_APPOINTMENT_END_WHOLE, &nd::LID_OWNER_CRITICAL_CHANGE, &nd::LID_ATTENDEE_CRITICAL_CHANGE, &nd::LID_APPOINTMENT_RECUR, &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_RECUR];
    let tags = named(&mut ol, &defs).await;
    let start = chrono::NaiveDate::from_ymd_opt(2026, 12, 29).unwrap().and_hms_opt(8, 0, 0).unwrap().and_utc();
    let owner = chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap().and_hms_opt(10, 0, 0).unwrap().and_utc();
    let attendee = owner + Duration::hours(5);
    let props = vec![
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Appointment".into())),
        (t::SUBJECT, PropValue::Unicode("Important".into())),
        (t::IMPORTANCE, PropValue::I32(2)),
        (tags[0], PropValue::SysTime(crate::pv::filetime(start))),
        (tags[1], PropValue::SysTime(crate::pv::filetime(start + Duration::minutes(60)))),
        (tags[2], PropValue::SysTime(crate::pv::filetime(owner))),
        (tags[3], PropValue::SysTime(crate::pv::filetime(attendee))),
    ];
    let mut req = create_message(0, 1, fid_for_folder_row(cal));
    req.extend(set_props(1, &props));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let mine = calendar_of(&e, alice).await;
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].importance, ex_pim::Importance::High);
    assert_eq!(mine[0].dtstamp, Some(owner));
    assert_eq!(mine[0].attendee_critical_change, Some(attendee));
    // Read back over MAPI.
    let items = e.state.store.items(alice, cal).await.unwrap();
    let names = crate::named::NamedMap::default();
    names.load(&e.state.store, alice).await;
    let back = crate::pim::to_props(&items[0].item_class, &items[0].subject, &items[0].props, &names);
    assert_eq!(back.get(&0x0017), Some(&PropValue::I32(2)));
    assert_eq!(back.get(&names.id_of(&nd::LID_OWNER_CRITICAL_CHANGE).unwrap()), Some(&PropValue::SysTime(crate::pv::filetime(owner))));
    assert_eq!(back.get(&names.id_of(&nd::LID_ATTENDEE_CRITICAL_CHANGE).unwrap()), Some(&PropValue::SysTime(crate::pv::filetime(attendee))));
    // Sent: the attendee's copy has the importance.
    let mut p2 = props.clone();
    p2[1].1 = PropValue::Unicode("Important too".into());
    let rc = send(&mut ol, cal, p2, &[(0, 1, "Bob", BOB)]).await;
    assert_eq!(rc, 0);
    let bob_cal = e.state.store.folder_by_role(bob, FolderRole::Calendar).await.unwrap().id;
    let got = wait_for(&e, bob, bob_cal, |i| !i.is_empty()).await;
    assert_eq!(CalendarItem::from_props(&got[0].props).importance, ex_pim::Importance::High);
}

/// The recipient table of the organizer's item carries each attendee's track status, its time and a counter proposal.
#[test]
fn the_recipient_rows_of_an_organizer_item_carry_track_status_and_proposed_times() {
    use ex_pim::{Attendee, AttendeeDetail, AttendeeKind};
    let t0 = chrono::Utc::now();
    let (ps, pe) = (t0 + Duration::hours(24), t0 + Duration::hours(25));
    let at = |e: &str, r| Attendee { name: e.into(), email: e.into(), kind: AttendeeKind::Required, response: r };
    let c = CalendarItem {
        attendees: vec![at("bob@x.test", ResponseStatus::Tentative), at("carol@x.test", ResponseStatus::NotResponded)],
        attendee_details: vec![AttendeeDetail { email: "bob@x.test".into(), reply_time: Some(t0), proposed_start: Some(ps), proposed_end: Some(pe), ..Default::default() }],
        ..Default::default()
    };
    let rows = crate::rop_msg::attendee_recips(&c);
    let get = |r: &crate::view::Recip, tag: PropTag| crate::view::recip_prop(r, tag, 1252);
    assert_eq!(get(&rows[0], t::RECIPIENT_TRACK_STATUS), Some(PropValue::I32(2)));
    assert_eq!(get(&rows[0], t::RECIPIENT_PROPOSED), Some(PropValue::Bool(true)));
    assert_eq!(get(&rows[0], t::RECIPIENT_PROPOSED_START_TIME), Some(PropValue::SysTime(crate::pv::filetime(ps))));
    assert_eq!(get(&rows[0], t::RECIPIENT_PROPOSED_END_TIME), Some(PropValue::SysTime(crate::pv::filetime(pe))));
    assert_eq!(get(&rows[0], t::RECIPIENT_TRACK_STATUS_TIME), Some(PropValue::SysTime(crate::pv::filetime(t0))));
    assert_eq!(get(&rows[1], t::RECIPIENT_TRACK_STATUS), Some(PropValue::I32(0)));
    assert_eq!(get(&rows[1], t::RECIPIENT_PROPOSED), None);
}

/// What Outlook's request says beyond subject, times and place.
const REQUEST_DEFS: [&crate::named::NamedDef; 12] = [
    &nd::LID_GLOBAL_OBJECT_ID,
    &nd::LID_CLEAN_GLOBAL_OBJECT_ID,
    &nd::LID_REMINDER_SET,
    &nd::LID_REMINDER_DELTA,
    &nd::LID_APPOINTMENT_START_WHOLE,
    &nd::LID_APPOINTMENT_END_WHOLE,
    &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_START_DISPLAY,
    &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_END_DISPLAY,
    &nd::LID_BUSY_STATUS,
    &nd::LID_INTENDED_BUSY_STATUS,
    &nd::LID_APPOINTMENT_NOT_ALLOW_PROPOSE,
    &nd::LID_APPOINTMENT_SEQUENCE,
];

fn outlook_request(tags: &[PropTag], start: chrono::DateTime<chrono::Utc>, reminder: i32, sequence: i32) -> Vec<(PropTag, PropValue)> {
    vec![
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Schedule.Meeting.Request".into())),
        (t::SUBJECT, PropValue::Unicode("Review".into())),
        (PropTag::new(0x0036, crate::props::pt::LONG), PropValue::I32(2)),
        (PropTag::new(0x1013, crate::props::pt::BINARY), PropValue::Binary(b"<html><body><b>Agenda</b> <a href=\"https://meet.test/1\">join</a></body></html>".to_vec())),
        (tags[0], PropValue::Binary(goid_bytes())),
        (tags[1], PropValue::Binary(goid_bytes())),
        (tags[2], PropValue::Bool(true)),
        (tags[3], PropValue::I32(reminder)),
        (tags[4], PropValue::SysTime(crate::pv::filetime(start))),
        (tags[5], PropValue::SysTime(crate::pv::filetime(start + Duration::minutes(30)))),
        (tags[6], PropValue::Binary(unhex(RECUR_TZ))),
        (tags[7], PropValue::Binary(unhex(RECUR_TZ))),
        (tags[8], PropValue::I32(1)),
        (tags[9], PropValue::I32(3)),
        (tags[10], PropValue::Bool(true)),
        (tags[11], PropValue::I32(sequence)),
    ]
}

// Outlook in cached mode submits the request before it uploads its calendar item, so the request is made from the
// message alone.
#[tokio::test]
async fn a_request_submitted_before_its_calendar_item_keeps_what_outlook_wrote() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let bob_cal = e.state.store.folder_by_role(bob, FolderRole::Calendar).await.unwrap().id;
    let tags = named(&mut ol, &REQUEST_DEFS).await;
    let start = delivery(2031, 5, 6);
    assert_eq!(send(&mut ol, drafts, outlook_request(&tags, start, 30, 0), &[(0, 1, "Bob", BOB)]).await, 0);
    let got = wait_for(&e, bob, bob_cal, |i| !i.is_empty()).await;
    let c = CalendarItem::from_props(&got[0].props);
    assert_eq!(c.start, Some(start));
    assert_eq!(c.reminder_minutes, Some(30));
    assert_eq!(ex_cal::Zone::resolve(c.timezone.as_deref().unwrap()).unwrap().windows_name().as_deref(), Some("W. Europe Standard Time"));
    assert_eq!(c.sensitivity, ex_pim::Sensitivity::Private);
    assert_eq!(c.busy, ex_pim::BusyStatus::Tentative);
    assert_eq!(c.extra.get("intended_busy").and_then(|v| v.as_str()), Some("OOF"));
    assert_eq!(c.allow_new_time_proposal, Some(false));
    let body = c.body.expect("body");
    assert_eq!(body.kind, ex_pim::BodyKind::Html);
    assert!(body.text.contains("https://meet.test/1"), "{}", body.text);

    // The organizer changes the time; the item in the calendar is the one Outlook uploaded: not marked as sent, with
    // the organizer's own reminder.
    let cal = e.state.store.folder_by_role(alice, FolderRole::Calendar).await.unwrap().id;
    let items = e.state.store.items(alice, cal).await.unwrap();
    let mut mine = CalendarItem::from_props(&items[0].props);
    (mine.is_meeting, mine.meeting_request_sent, mine.organizer, mine.reminder_minutes) = (false, false, None, Some(5));
    e.state.store.update_props(alice, items[0].id, "Review", &mine.to_props()).await.unwrap();
    let later = start + Duration::hours(2);
    // 1525252321: "the recipient's default reminder".
    assert_eq!(send(&mut ol, drafts, outlook_request(&tags, later, 1_525_252_321, 1), &[(0, 1, "Bob", BOB)]).await, 0);
    let got = wait_for(&e, bob, bob_cal, |i| i.iter().any(|i| CalendarItem::from_props(&i.props).start == Some(later))).await;
    assert_eq!(got.len(), 1);
    let c = CalendarItem::from_props(&got[0].props);
    assert_eq!((c.start, c.sequence), (Some(later), 1), "an update, not a new request");
    assert_eq!(c.reminder_minutes, Some(30), "an update leaves the attendee's reminder");
    let mine = calendar_of(&e, alice).await;
    assert_eq!((mine.len(), mine[0].sequence, mine[0].reminder_minutes), (1, 1, Some(5)));
}

#[tokio::test]
async fn a_recurring_request_submitted_before_its_calendar_item_stays_a_series() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let mut props = recurring_props(&named(&mut ol, &RECUR_DEFS).await);
    let tags = named(&mut ol, &REQUEST_DEFS).await;
    props[0].1 = PropValue::Unicode("IPM.Schedule.Meeting.Request".into());
    props.extend([(tags[0], PropValue::Binary(goid_bytes())), (tags[1], PropValue::Binary(goid_bytes())), (tags[2], PropValue::Bool(true)), (tags[3], PropValue::I32(1_525_252_321))]);
    assert_eq!(send(&mut ol, drafts, props, &[(0, 1, "Bob", BOB)]).await, 0);
    let bob_cal = e.state.store.folder_by_role(bob, FolderRole::Calendar).await.unwrap().id;
    let got = wait_for(&e, bob, bob_cal, |i| !i.is_empty()).await;
    let c = CalendarItem::from_props(&got[0].props);
    assert_eq!(c.recurrence.as_ref().map(|r| r.interval), Some(2));
    assert_eq!(c.reminder_minutes, Some(15));
    assert_eq!(ex_cal::Zone::for_item(&c).windows_name().as_deref(), Some("W. Europe Standard Time"));

    // One occurrence is moved: the series stays, the occurrence becomes an exception on both sides.
    let occ = chrono::NaiveDate::from_ymd_opt(2027, 1, 12).unwrap();
    let original = occ.and_hms_opt(8, 0, 0).unwrap().and_utc();
    let mut moved = outlook_request(&tags, original + Duration::hours(2), 15, 1);
    let instance = PropValue::Binary(GlobalObjectId::from_uid("outlook-test-meeting@mapi.test").for_instance(occ).to_bytes());
    moved[4].1 = instance.clone();
    assert_eq!(send(&mut ol, drafts, moved, &[(0, 1, "Bob", BOB)]).await, 0);
    let got = wait_for(&e, bob, bob_cal, |i| i.iter().any(|i| !CalendarItem::from_props(&i.props).exceptions.is_empty())).await;
    assert_eq!(got.len(), 1);
    let theirs = CalendarItem::from_props(&got[0].props);
    let mine = calendar_of(&e, alice).await;
    assert_eq!(mine.len(), 1);
    for s in [&theirs, &mine[0]] {
        assert_eq!((s.start, s.recurrence.is_some()), (c.start, true), "the series stays where it was");
        assert_eq!(s.exceptions.iter().map(|x| (x.original_start, x.start)).collect::<Vec<_>>(), [(Some(original), Some(original + Duration::hours(2)))]);
    }

    // One occurrence is cancelled: only that one goes.
    let gone = chrono::NaiveDate::from_ymd_opt(2027, 1, 26).unwrap();
    let mut cancel = outlook_request(&tags, gone.and_hms_opt(8, 0, 0).unwrap().and_utc(), 15, 2);
    cancel[0].1 = PropValue::Unicode("IPM.Schedule.Meeting.Canceled".into());
    cancel[4].1 = PropValue::Binary(GlobalObjectId::from_uid("outlook-test-meeting@mapi.test").for_instance(gone).to_bytes());
    assert_eq!(send(&mut ol, drafts, cancel, &[(0, 1, "Bob", BOB)]).await, 0);
    let got = wait_for(&e, bob, bob_cal, |i| i.iter().any(|i| !CalendarItem::from_props(&i.props).deleted_occurrences.is_empty())).await;
    let theirs = CalendarItem::from_props(&got[0].props);
    assert!(!theirs.is_cancelled && theirs.recurrence.is_some());
    assert_eq!(theirs.deleted_occurrences, [gone.and_hms_opt(8, 0, 0).unwrap().and_utc()]);
    assert_eq!(theirs.exceptions.len(), 1);
}

// The request is the client's message, attachments included.
#[tokio::test]
async fn a_request_carries_the_attachments_of_the_meeting() {
    use crate::props::pt;
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let tags = named(&mut ol, &REQUEST_DEFS).await;
    let data: Vec<u8> = (0..=255).collect();
    let mut req = create_message(0, 1, fid_for_folder_row(drafts));
    req.extend(set_props(1, &outlook_request(&tags, delivery(2031, 5, 6), 15, 0)));
    req.extend(modify_recipients(1, &[(0, 1, "Bob", BOB)]));
    let mut w = Writer::new();
    hdr(&mut w, id::CREATE_ATTACHMENT, 1, Some(2));
    req.extend(w.into_vec());
    req.extend(set_props(
        2,
        &[
            (PropTag::new(0x3705, pt::LONG), PropValue::I32(1)),
            (PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode("Pr\u{fc}fung.bin".into())),
            (PropTag::new(0x370E, pt::UNICODE), PropValue::Unicode("application/x-test".into())),
            (PropTag::new(0x3701, pt::BINARY), PropValue::Binary(data.clone())),
        ],
    ));
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_ATTACHMENT).u8(0).u8(2).u8(2).u8(0x0A);
    req.extend(w.into_vec());
    req.extend(save_changes(1, 1));
    req.extend(simple(id::SUBMIT_MESSAGE, 1, &[0]));
    ol.exec(req).await;
    let inbox = inbox_row(&e, bob).await;
    let got = wait_for(&e, bob, inbox, |i| i.iter().any(|i| i.item_class == "IPM.Schedule.Meeting.Request")).await;
    let item = got.iter().find(|i| i.item_class == "IPM.Schedule.Meeting.Request").expect("a meeting request");
    assert!(info_of(item).unwrap().has_attachments);
    let doc = crate::mimeview::MimeDoc::parse(&e.state.store.item_content(item).await.unwrap());
    let file = doc.attachments.iter().find(|a| a.name == "Pr\u{fc}fung.bin").unwrap_or_else(|| panic!("{:?}", doc.attachments));
    assert_eq!((file.content_type.as_str(), &file.data), ("application/x-test", &data));
    assert!(doc.html.is_some_and(|h| h.contains("https://meet.test/1")));
    // The attendee's item has the file; so has the organizer's.
    for who in [bob, alice] {
        let cal = calendar_of(&e, who).await;
        assert_eq!(cal.len(), 1);
        assert_eq!(cal[0].attachments.len(), 1);
        assert_eq!(cal[0].attachments[0].name, "Pr\u{fc}fung.bin");
        assert_eq!(ex_assist::meeting::Attachment::from_pim(&cal[0].attachments[0]).data, data);
    }
}

/// The values of `cols` of the only message of class `class` in `folder`, as a client's contents table shows them.
async fn columns(ol: &mut Ol<'_>, folder: i64, class: &str, cols: &[PropTag]) -> Vec<Option<PropValue>> {
    let mut all = vec![t::MESSAGE_CLASS];
    all.extend_from_slice(cols);
    let mut req = open_folder(0, 1, fid_for_folder_row(folder));
    req.extend(contents_table(1, 2, 0));
    req.extend(set_columns(2, &all));
    ol.exec(req).await;
    let out = ol.exec(query_rows(2, true, 50)).await;
    let (_, rows) = parse_rows(&out, &all);
    let mine: Vec<_> = rows.iter().filter(|r| matches!(&r[0], crate::props::Cell::Value(PropValue::Unicode(c)) if c == class)).collect();
    assert_eq!(mine.len(), 1, "one {class}");
    mine[0][1..].iter().map(|c| if let crate::props::Cell::Value(v) = c { Some(v.clone()) } else { None }).collect()
}

/// Bob invites Alice; what Alice's Outlook reads of the request and of the tentative calendar item, and what stays of
/// the meeting when Outlook writes the accepted item the way it does (a new item with the properties of the old one).
#[tokio::test]
async fn a_received_request_and_its_calendar_item_say_who_invited_and_survive_the_accept() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let mut bol = Ol::start(&e, BOB).await;
    let bob_cal = e.state.store.folder_by_role(bob, FolderRole::Calendar).await.unwrap().id;
    let times = named(&mut bol, &[&nd::LID_APPOINTMENT_START_WHOLE, &nd::LID_APPOINTMENT_END_WHOLE]).await;
    let start = delivery(2031, 6, 6);
    let rc = send(
        &mut bol,
        bob_cal,
        vec![
            (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Appointment".into())),
            (t::SUBJECT, PropValue::Unicode("Planning".into())),
            (times[0], PropValue::SysTime(crate::pv::filetime(start))),
            (times[1], PropValue::SysTime(crate::pv::filetime(start + Duration::hours(1)))),
        ],
        &[(0, 1, "Alice Example", ALICE)],
    )
    .await;
    assert_eq!(rc, 0);
    let cal = e.state.store.folder_by_role(alice, FolderRole::Calendar).await.unwrap().id;
    let inbox = inbox_row(&e, alice).await;
    assert_eq!(wait_for(&e, alice, cal, |i| !i.is_empty()).await.len(), 1);
    wait_for(&e, alice, inbox, |i| !i.is_empty()).await;

    let mut ol = Ol::start(&e, ALICE).await;
    let n = named(&mut ol, &[&nd::LID_APPOINTMENT_STATE_FLAGS, &nd::LID_RESPONSE_STATUS, &nd::LID_F_INVITED]).await;
    let response_requested = PropTag::new(0x0063, crate::props::pt::BOOLEAN);
    let reply_requested = PropTag::new(0x0C17, crate::props::pt::BOOLEAN);
    let organizer_name = PropTag::new(0x0042, crate::props::pt::UNICODE);
    let organizer_address = PropTag::new(0x0065, crate::props::pt::UNICODE);
    let cols = [n[0], n[1], response_requested, reply_requested, n[2], organizer_name, organizer_address];

    let item = columns(&mut ol, cal, "IPM.Appointment", &cols).await;
    assert_eq!(item[0], Some(PropValue::I32(3)), "a received meeting");
    assert_eq!(item[1], Some(PropValue::I32(5)), "not responded");
    assert_eq!(item[2], Some(PropValue::Bool(true)));
    assert_eq!(item[3], Some(PropValue::Bool(true)));
    assert_eq!(item[4], Some(PropValue::Bool(false)));
    let Some(PropValue::Unicode(name)) = item[5].clone() else { panic!("organizer name") };
    assert_eq!(item[6], Some(PropValue::Unicode(BOB.into())));

    let request = columns(&mut ol, inbox, "IPM.Schedule.Meeting.Request", &cols).await;
    assert_eq!(request[0], Some(PropValue::I32(3)));
    assert_eq!(request[1], None, "a request has no response status");
    assert_eq!(request[2], Some(PropValue::Bool(true)));
    assert_eq!(request[3], Some(PropValue::Bool(true)));
    assert_eq!(request[4], Some(PropValue::Bool(true)));

    // Outlook accepts: a new calendar item with what it read, the organizer among its recipients; then the answer.
    let goid_tags = named(&mut ol, &[&nd::LID_GLOBAL_OBJECT_ID]).await;
    let goid = columns(&mut ol, cal, "IPM.Appointment", &goid_tags).await[0].clone().expect("global object id");
    let old = e.state.store.items(alice, cal).await.unwrap()[0].clone();
    e.state.store.delete_item(alice, old.id).await.unwrap();
    let tags = named(&mut ol, &[&nd::LID_APPOINTMENT_START_WHOLE, &nd::LID_APPOINTMENT_END_WHOLE]).await;
    let mut req = create_message(0, 1, fid_for_folder_row(cal));
    req.extend(set_props(
        1,
        &[
            (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Appointment".into())),
            (t::SUBJECT, PropValue::Unicode("Planning".into())),
            (tags[0], PropValue::SysTime(crate::pv::filetime(start))),
            (tags[1], PropValue::SysTime(crate::pv::filetime(start + Duration::hours(1)))),
            (goid_tags[0], goid.clone()),
            (n[0], PropValue::I32(3)),
            (n[1], PropValue::I32(3)),
            (response_requested, PropValue::Bool(true)),
            (organizer_name, PropValue::Unicode(name.clone())),
            (PropTag::new(0x0064, crate::props::pt::UNICODE), PropValue::Unicode("SMTP".into())),
            (organizer_address, PropValue::Unicode(BOB.into())),
        ],
    ));
    req.extend(recipients_with_flags(1, &[(1, name.as_str(), BOB, 3), (1, "Alice Example", ALICE, 1)]));
    req.extend(save_changes(1, 1));
    ol.exec(req).await;
    let mine = calendar_of(&e, alice).await;
    assert_eq!(mine.len(), 1);
    assert!(mine[0].is_meeting && mine[0].is_received, "still a received meeting");
    assert_eq!(mine[0].my_response, Some(ResponseStatus::Accepted));
    assert_eq!(mine[0].organizer.as_ref().map(|o| o.email.as_str()), Some(BOB));
    assert_eq!(mine[0].attendees.iter().map(|a| a.email.as_str()).collect::<Vec<_>>(), vec![ALICE], "the organizer row is no attendee");
    let item = columns(&mut ol, cal, "IPM.Appointment", &cols).await;
    assert_eq!(item[0], Some(PropValue::I32(3)));
    assert_eq!(item[1], Some(PropValue::I32(3)));
    assert_eq!(item[6], Some(PropValue::Unicode(BOB.into())));

    let drafts = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let rc = send(
        &mut ol,
        drafts,
        vec![(t::MESSAGE_CLASS, PropValue::Unicode("IPM.Schedule.Meeting.Resp.Pos".into())), (t::SUBJECT, PropValue::Unicode("Accepted: Planning".into())), (goid_tags[0], goid)],
        &[(0, 1, name.as_str(), BOB)],
    )
    .await;
    assert_eq!(rc, 0, "response submit");
    let mut tracked = Vec::new();
    for _ in 0..60 {
        tracked = calendar_of(&e, bob).await;
        if tracked[0].attendees[0].response == ResponseStatus::Accepted {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(tracked[0].attendees[0].response, ResponseStatus::Accepted);
    let bob_inbox = inbox_row(&e, bob).await;
    let answers = wait_for(&e, bob, bob_inbox, |i| !i.is_empty()).await;
    assert_eq!(answers.iter().map(|i| i.subject.as_str()).collect::<Vec<_>>(), vec!["Accepted: Planning"], "one prefix");
}

/// RopModifyRecipients with PidTagRecipientFlags, which marks the organizer's row.
fn recipients_with_flags(idx: u8, rows: &[(u8, &str, &str, i32)]) -> Vec<u8> {
    use crate::props::{Cell, Style, pt};
    let cols = [PropTag::new(0x3001, pt::UNICODE), PropTag::new(0x3003, pt::UNICODE), t::RECIPIENT_FLAGS];
    let mut w = Writer::new();
    hdr(&mut w, id::MODIFY_RECIPIENTS, idx, None);
    w.u16(cols.len() as u16);
    for c in cols {
        w.u32(c.0);
    }
    w.u16(rows.len() as u16);
    for (i, (ty, name, addr, flags)) in rows.iter().enumerate() {
        let mut row = Writer::new();
        row.u16(0x0003 | 0x0008 | 0x0010 | 0x0200).utf16z(addr).utf16z(name);
        row.u16(cols.len() as u16);
        let cells = [Cell::Value(PropValue::Unicode((*name).into())), Cell::Value(PropValue::Unicode((*addr).into())), Cell::Value(PropValue::I32(*flags))];
        crate::props::write_row(&mut row, &cols, &cells, Style::Rop);
        w.u32(i as u32).u8(*ty).u16(row.len() as u16).bytes(row.as_slice());
    }
    w.into_vec()
}
