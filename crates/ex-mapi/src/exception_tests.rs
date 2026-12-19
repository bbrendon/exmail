//! Exception attachments: the embedded-message attachments Exchange keeps for the modified occurrences of a series,
//! read and written the way Outlook does.

use crate::ids::{fid_for_folder_row, mid_for_item_row};
use crate::named_defs as nd;
use crate::props::{PropTag, PropValue, Style, pt, read_row};
use crate::ptags as t;
use crate::pv::filetime;
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::env;
use crate::wire::{Reader, Writer};
use chrono::{TimeZone, Utc};
use ex_pim::{BusyStatus, CalendarException, CalendarItem, Recurrence, RecurrencePattern, RecurrenceRange};
use ex_store::{FolderRole, Flags, NewItem};

fn series() -> CalendarItem {
    // Daily 08:00-09:00 Berlin time (07:00Z in winter), five occurrences from 2030-01-14.
    let start = Utc.with_ymd_and_hms(2030, 1, 14, 7, 0, 0).unwrap();
    let mut c = CalendarItem {
        uid: "ex-series@example.test".into(),
        subject: "Daily".into(),
        start: Some(start),
        end: Some(start + chrono::Duration::hours(1)),
        busy: BusyStatus::Busy,
        timezone: Some("W. Europe Standard Time".into()),
        recurrence: Some(Recurrence { pattern: RecurrencePattern::Daily, interval: 1, range: RecurrenceRange::Count { occurrences: 5 }, first_day_of_week: None }),
        ..Default::default()
    };
    c.exceptions.push(CalendarException {
        original_start: Some(start + chrono::Duration::days(2)),
        start: Some(start + chrono::Duration::days(2) + chrono::Duration::hours(3)),
        end: Some(start + chrono::Duration::days(2) + chrono::Duration::hours(4)),
        subject: "Daily (moved)".into(),
        location: "Room 4".into(),
        busy: BusyStatus::Tentative,
        body: Some(ex_pim::Body::text("only this day")),
        ..Default::default()
    });
    c
}

fn row_cells(out: &[u8], rop: u8, tags: &[PropTag]) -> Vec<crate::props::Cell> {
    let mut r = Reader::new(out);
    let rsp = Rsp::next(&mut r, rop);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    read_row(&mut b, tags, Style::Rop).unwrap()
}

#[tokio::test]
async fn a_series_with_a_modified_occurrence_has_an_exception_attachment_with_an_embedded_message() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let cal = e.state.store.folder_by_role(alice, FolderRole::Calendar).await.unwrap().id;
    let c = series();
    let item = e.state.store.create_item(alice, cal, NewItem { item_class: "IPM.Appointment".into(), subject: c.subject.clone(), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_folder(0, 1, fid_for_folder_row(cal));
    req.extend(open_message_mode(0, 2, fid_for_folder_row(cal), mid_for_item_row(item.id), 1));
    ol.exec(req).await;
    // PidTagHasAttachments, then the attachment table.
    let out = ol.exec(get_props(2, &[t::HAS_ATTACHMENTS])).await;
    assert_eq!(val(&row_cells(&out, id::GET_PROPERTIES_SPECIFIC, &[t::HAS_ATTACHMENTS])[0]), &PropValue::Bool(true));
    let mut w = Writer::new();
    hdr(&mut w, id::GET_ATTACHMENT_TABLE, 2, Some(3));
    w.u8(0);
    ol.exec(w.into_vec()).await;
    let cols = [PropTag::new(0x0E21, pt::LONG), PropTag::new(0x3705, pt::LONG), PropTag::new(0x3001, pt::UNICODE), PropTag::new(0x7FFB, pt::SYSTIME), PropTag::new(0x7FFC, pt::SYSTIME), PropTag::new(0x7FFE, pt::BOOLEAN), PropTag::new(0x7FFD, pt::LONG)];
    let mut req = set_columns(3, &cols);
    req.extend(query_rows(3, true, 10));
    let out = ol.exec(req).await;
    let (_, rows) = parse_rows(&out[out.iter().position(|b| *b == id::QUERY_ROWS).unwrap()..], &cols);
    assert_eq!(rows.len(), 1, "one exception, one attachment (a deleted occurrence has none)");
    assert_eq!(val(&rows[0][1]), &PropValue::I32(5));
    assert_eq!(text(&rows[0][2]), "Untitled");
    // Wall-clock times of the series' zone (CET: 07:00Z is 08:00), as time stamps; the moved start is 3 hours later.
    assert_eq!(val(&rows[0][3]), &PropValue::SysTime(filetime(Utc.with_ymd_and_hms(2030, 1, 16, 11, 0, 0).unwrap())));
    assert_eq!(val(&rows[0][4]), &PropValue::SysTime(filetime(Utc.with_ymd_and_hms(2030, 1, 16, 12, 0, 0).unwrap())));
    assert_eq!(val(&rows[0][5]), &PropValue::Bool(true));
    assert_eq!(val(&rows[0][6]), &PropValue::I32(2));
    // The embedded message carries the exception's values.
    let num = match val(&rows[0][0]) {
        PropValue::I32(n) => *n as u32,
        o => panic!("{o:?}"),
    };
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_ATTACHMENT, 2, Some(4));
    w.u8(0).u32(num);
    assert_eq!(&ol.exec(w.into_vec()).await[2..6], &[0, 0, 0, 0]);
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_EMBEDDED_MESSAGE, 4, Some(5));
    w.u16(0x04E4).u8(0);
    assert_eq!(&ol.exec(w.into_vec()).await[2..6], &[0, 0, 0, 0], "OpenEmbeddedMessage");
    let tags = [t::MESSAGE_CLASS, t::SUBJECT, t::BODY, t::START_DATE, t::END_DATE];
    let cells = row_cells(&ol.exec(get_props(5, &tags)).await, id::GET_PROPERTIES_SPECIFIC, &tags);
    assert_eq!(text(&cells[0]), "IPM.OLE.CLASS.{00061055-0000-0000-C000-000000000046}");
    assert_eq!(text(&cells[1]), "Daily (moved)");
    assert_eq!(text(&cells[2]).trim_end(), "only this day");
    assert_eq!(val(&cells[3]), &PropValue::SysTime(filetime(Utc.with_ymd_and_hms(2030, 1, 16, 10, 0, 0).unwrap())));
}

#[tokio::test]
async fn an_exception_written_with_its_embedded_message_is_stored_with_the_body() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let cal = e.state.store.folder_by_role(alice, FolderRole::Calendar).await.unwrap().id;
    let mut ol = Ol::start(&e, ALICE).await;
    let defs = [&nd::LID_APPOINTMENT_START_WHOLE, &nd::LID_APPOINTMENT_END_WHOLE, &nd::LID_APPOINTMENT_RECUR, &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_RECUR];
    let mut w = Writer::new();
    hdr(&mut w, id::GET_PROPERTY_IDS_FROM_NAMES, 0, None);
    w.u8(0x02).u16(defs.len() as u16);
    for d in defs {
        w.u8(0).guid(&d.set).u32(lid_of(d));
    }
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let mut b = Rsp::next(&mut r, id::GET_PROPERTY_IDS_FROM_NAMES).r;
    assert_eq!(b.u16().unwrap() as usize, defs.len());
    let tags: Vec<PropTag> = defs.iter().map(|d| PropTag::new(b.u16().unwrap(), d.ptype)).collect();

    // The blob Outlook writes for the series with its exception; the exception's own message is an attachment.
    let model = series();
    let derived = ex_cal::mapi_recur::MapiProps::of(&model, Utc::now()).unwrap();
    let start = model.start.unwrap();
    let local = |t: chrono::DateTime<Utc>| filetime(t + chrono::Duration::hours(1));
    let moved = model.exceptions[0].clone();
    let props = vec![
        (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Appointment".into())),
        (t::SUBJECT, PropValue::Unicode("Daily".into())),
        (tags[0], PropValue::SysTime(filetime(start))),
        (tags[1], PropValue::SysTime(filetime(start + chrono::Duration::hours(1)))),
        (tags[2], PropValue::Binary(derived.blob.clone())),
        (tags[3], PropValue::Binary(derived.tz_definition.clone())),
    ];
    let mut req = create_message(0, 1, fid_for_folder_row(cal));
    req.extend(set_props(1, &props));
    let mut w = Writer::new();
    hdr(&mut w, id::CREATE_ATTACHMENT, 1, Some(2));
    req.extend(w.into_vec());
    req.extend(set_props(
        2,
        &[
            (PropTag::new(0x3705, pt::LONG), PropValue::I32(5)),
            (PropTag::new(0x7FFB, pt::SYSTIME), PropValue::SysTime(local(moved.start.unwrap()))),
            (PropTag::new(0x7FFC, pt::SYSTIME), PropValue::SysTime(local(moved.end.unwrap()))),
            (PropTag::new(0x7FFE, pt::BOOLEAN), PropValue::Bool(true)),
        ],
    ));
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_EMBEDDED_MESSAGE, 2, Some(3));
    w.u16(0x04E4).u8(2);
    req.extend(w.into_vec());
    req.extend(set_props(3, &[(t::MESSAGE_CLASS, PropValue::Unicode(crate::pim::EXCEPTION_CLASS.into())), (t::SUBJECT, PropValue::Unicode("Daily (moved)".into())), (t::BODY, PropValue::Unicode("only this day".into()))]));
    req.extend(save_changes(3, 3));
    let mut w = Writer::new();
    w.u8(id::SAVE_CHANGES_ATTACHMENT).u8(0).u8(2).u8(2).u8(0x0A);
    req.extend(w.into_vec());
    req.extend(save_changes(1, 1));
    let out = ol.exec(req).await;
    let items: Vec<CalendarItem> = e.state.store.items(alice, cal).await.unwrap().iter().map(|i| CalendarItem::from_props(&i.props)).collect();
    assert_eq!(items.len(), 1, "{out:02x?}");
    assert_eq!(items[0].exceptions.len(), 1);
    let x = &items[0].exceptions[0];
    assert_eq!(x.body.as_ref().map(|b| b.text.trim_end().to_owned()), Some("only this day".to_owned()));
    assert_eq!(x.start, moved.start);
    assert_eq!(x.busy, BusyStatus::Tentative, "from the blob");
    assert_eq!(x.location, "Room 4");
}

#[tokio::test]
async fn the_original_message_of_a_delivery_report_opens_as_its_embedded_message() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let inbox = e.state.store.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id;
    let item = e.state.store.append_message(alice, inbox, &crate::ics_tests::dsn_mail("opened"), Flags::default(), &[], None).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_folder(0, 1, fid_for_folder_row(inbox));
    req.extend(open_message_mode(0, 2, fid_for_folder_row(inbox), mid_for_item_row(item.id), 0));
    ol.exec(req).await;
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_ATTACHMENT, 2, Some(4));
    w.u8(0).u32(0);
    assert_eq!(&ol.exec(w.into_vec()).await[2..6], &[0, 0, 0, 0], "OpenAttachment");
    let tags = [t::ATTACH_METHOD, t::DISPLAY_NAME];
    let cells = row_cells(&ol.exec(get_props(4, &tags)).await, id::GET_PROPERTIES_SPECIFIC, &tags);
    assert_eq!(val(&cells[0]), &PropValue::I32(5));
    assert_eq!(text(&cells[1]), "opened");
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_EMBEDDED_MESSAGE, 4, Some(5));
    w.u16(0x04E4).u8(0);
    assert_eq!(&ol.exec(w.into_vec()).await[2..6], &[0, 0, 0, 0], "OpenEmbeddedMessage");
    // The message the message/rfc822 part holds, not an empty message.
    let tags = [t::MESSAGE_CLASS, t::SUBJECT, PropTag::new(0x0C1F, pt::UNICODE)];
    let cells = row_cells(&ol.exec(get_props(5, &tags)).await, id::GET_PROPERTIES_SPECIFIC, &tags);
    assert_eq!(text(&cells[0]), "IPM.Note");
    assert_eq!(text(&cells[1]), "opened");
    assert_eq!(text(&cells[2]), "alice@example.test");
}

// The attachments of a calendar item are in its attachment table like those of a message; a series has its
// exceptions there too. What Outlook saves without touching them leaves them alone.
#[tokio::test]
async fn files_of_an_appointment_are_listed_opened_and_survive_a_save() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let cal = e.state.store.folder_by_role(alice, FolderRole::Calendar).await.unwrap().id;
    let file = |name: &str, data: &[u8], inline: bool| ex_assist::meeting::Attachment { name: name.into(), content_type: "application/pdf".into(), inline, data: data.to_vec(), ..Default::default() }.to_pim();
    let mut c = series();
    c.attachments = vec![file("plan.pdf", b"plan bytes", false)];
    let item = e.state.store.create_item(alice, cal, NewItem { item_class: "IPM.Appointment".into(), subject: c.subject.clone(), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_folder(0, 1, fid_for_folder_row(cal));
    req.extend(open_message_mode(0, 2, fid_for_folder_row(cal), mid_for_item_row(item.id), 1));
    ol.exec(req).await;
    let mut w = Writer::new();
    hdr(&mut w, id::GET_ATTACHMENT_TABLE, 2, Some(3));
    w.u8(0);
    ol.exec(w.into_vec()).await;
    let cols = [PropTag::new(0x0E21, pt::LONG), PropTag::new(0x3705, pt::LONG), PropTag::new(0x3001, pt::UNICODE)];
    let mut req = set_columns(3, &cols);
    req.extend(query_rows(3, true, 10));
    let out = ol.exec(req).await;
    let (_, rows) = parse_rows(&out[out.iter().position(|b| *b == id::QUERY_ROWS).unwrap()..], &cols);
    assert_eq!(rows.iter().map(|r| text(&r[2])).collect::<Vec<_>>(), ["Untitled", "plan.pdf"]);
    assert_eq!((val(&rows[1][0]), val(&rows[1][1])), (&PropValue::I32(1), &PropValue::I32(1)));
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_ATTACHMENT, 2, Some(4));
    w.u8(0).u32(1);
    assert_eq!(&ol.exec(w.into_vec()).await[2..6], &[0, 0, 0, 0]);
    let tags = [PropTag::new(0x3701, pt::BINARY), PropTag::new(0x370E, pt::UNICODE)];
    let cells = row_cells(&ol.exec(get_props(4, &tags)).await, id::GET_PROPERTIES_SPECIFIC, &tags);
    assert_eq!(val(&cells[0]), &PropValue::Binary(b"plan bytes".to_vec()));
    assert_eq!(text(&cells[1]), "application/pdf");
    let mut req = set_props(2, &[(t::SUBJECT, PropValue::Unicode("Renamed".into()))]);
    req.extend(save_changes(2, 2));
    ol.exec(req).await;
    let after = e.state.store.item(alice, item.id).await.unwrap();
    assert_eq!(after.subject, "Renamed");
    assert_eq!(CalendarItem::from_props(&after.props).attachments, c.attachments);

    // The attachment flag, without exceptions: a file counts, a picture of the body does not.
    for (inline, flag) in [(false, true), (true, false)] {
        let one = CalendarItem { recurrence: None, exceptions: vec![], attachments: vec![file("p.png", b"x", inline)], ..series() };
        assert_eq!(crate::pim::has_file_attachments("IPM.Appointment", &one.to_props()), flag);
        assert_eq!(crate::pim::file_attachments("IPM.Appointment", &one.to_props(), 0).len(), 1);
    }
}
