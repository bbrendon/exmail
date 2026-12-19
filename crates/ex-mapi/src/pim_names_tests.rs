//! Items written outside MAPI (store, EWS, EAS, OWA) read through real ROPs: the named properties of their PIM
//! projection are registered in the mailbox when they are first used, so a client resolving the names without the create flag finds the values.

use crate::fx::{FxParser, Tok};
use crate::ids::{fid_for_folder_row, mid_for_item_row};
use crate::named::NamedDef;
use crate::named_defs as nd;
use crate::props::{Cell, PropTag, PropValue, read_row};
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::{Env, env};
use crate::wire::{Reader, Writer};
use chrono::{TimeZone, Utc};
use ex_assist::meeting::MeetingInfo;
use ex_pim::{Contact, Note, Task};
use ex_store::{FolderRole, Item, NewItem, NewMessage};
use serde_json::{Value, json};

/// RopGetPropertyIdsFromNames without the create flag, like a client reading an existing item.
async fn resolve(ol: &mut Ol<'_>, defs: &[&NamedDef]) -> Vec<PropTag> {
    let mut w = Writer::new();
    hdr(&mut w, id::GET_PROPERTY_IDS_FROM_NAMES, 0, None);
    w.u8(0).u16(defs.len() as u16);
    for d in defs {
        w.u8(0).guid(&d.set).u32(lid_of(d));
    }
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let mut rsp = Rsp::next(&mut r, id::GET_PROPERTY_IDS_FROM_NAMES);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.u16().unwrap() as usize, defs.len());
    defs.iter().map(|d| PropTag::new(rsp.r.u16().unwrap(), d.ptype)).collect()
}

async fn create(e: &Env, role: FolderRole, class: &str, subject: &str, props: Value, keywords: Vec<String>) -> (i64, Item) {
    let acct = account_id(e, ALICE).await;
    let folder = e.state.store.folder_by_role(acct, role).await.unwrap().id;
    let it = e.state.store.create_item(acct, folder, NewItem { item_class: class.into(), subject: subject.into(), props, flags: ex_store::Flags::default(), keywords }).await.unwrap();
    (folder, it)
}

/// GetProps of an opened message.
async fn message_props(ol: &mut Ol<'_>, folder: i64, item: i64, tags: &[PropTag]) -> Vec<Cell> {
    let fid = fid_for_folder_row(folder);
    let mut req = open_folder(0, 1, fid);
    req.extend(open_message(0, 2, fid, mid_for_item_row(item)));
    req.extend(get_props(2, tags));
    let out = ol.exec(req).await;
    let at = out.windows(2).rposition(|p| p == [id::GET_PROPERTIES_SPECIFIC, 2]).expect("GetProps response");
    let mut r = Reader::new(&out[at..]);
    let mut rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    assert_eq!(rsp.code, 0);
    read_row(&mut rsp.r, tags, crate::props::Style::Rop).unwrap()
}

/// A row of the folder's contents table with `tags` as columns.
async fn table_row(ol: &mut Ol<'_>, folder: i64, tags: &[PropTag]) -> Vec<Cell> {
    let mut req = open_folder(0, 1, fid_for_folder_row(folder));
    req.extend(contents_table(1, 2, 0));
    req.extend(set_columns(2, tags));
    req.extend(query_rows(2, true, 10));
    let out = ol.exec(req).await;
    let at = out.windows(2).rposition(|p| p == [id::QUERY_ROWS, 2]).expect("QueryRows response");
    let (_, mut rows) = parse_rows(&out[at..], tags);
    assert_eq!(rows.len(), 1);
    rows.remove(0)
}

/// RopFastTransferSourceCopyTo of an opened message, read to the end and tokenized.
async fn copy_to(ol: &mut Ol<'_>, folder: i64, item: i64) -> Vec<Tok> {
    let fid = fid_for_folder_row(folder);
    let mut req = open_folder(0, 1, fid);
    req.extend(open_message(0, 2, fid, mid_for_item_row(item)));
    let mut cp = Writer::new();
    hdr(&mut cp, id::FAST_TRANSFER_SOURCE_COPY_TO, 2, Some(3));
    cp.u8(0).u32(0x2000).u8(0x0B).u16(0);
    req.extend(cp.into_vec());
    let mut gb = Writer::new();
    hdr(&mut gb, id::FAST_TRANSFER_SOURCE_GET_BUFFER, 3, None);
    gb.u16(0xBABE).u16(0xFFFF);
    req.extend(gb.into_vec());
    let out = ol.exec(req).await;
    let at = out.windows(2).rposition(|p| p == [id::FAST_TRANSFER_SOURCE_COPY_TO, 3]).expect("CopyTo response");
    let mut p = FxParser::default();
    let mut first = true;
    let mut rest = out[at..].to_vec();
    loop {
        let mut r = Reader::new(&rest);
        if std::mem::take(&mut first) {
            assert_eq!(Rsp::next(&mut r, id::FAST_TRANSFER_SOURCE_COPY_TO).code, 0);
        }
        let mut rsp = Rsp::next(&mut r, id::FAST_TRANSFER_SOURCE_GET_BUFFER);
        assert_eq!(rsp.code, 0);
        let (status, _, _, _) = (rsp.r.u16().unwrap(), rsp.r.u16().unwrap(), rsp.r.u16().unwrap(), rsp.r.u8().unwrap());
        let n = rsp.r.u16().unwrap() as usize;
        p.push(rsp.r.bytes(n).unwrap());
        if status == 3 {
            break;
        }
        let mut gb = Writer::new();
        hdr(&mut gb, id::FAST_TRANSFER_SOURCE_GET_BUFFER, 3, None);
        gb.u16(0xBABE).u16(0xFFFF);
        rest = ol.exec(gb.into_vec()).await;
    }
    let mut toks = Vec::new();
    while let Some(t) = p.next().unwrap() {
        toks.push(t);
    }
    toks
}

/// The value of a named property in a CopyTo stream.
fn streamed<'a>(toks: &'a [Tok], def: &NamedDef) -> Option<&'a PropValue> {
    toks.iter().find_map(|t| match t {
        Tok::Prop { name: Some(k), value, .. } if *k == def.key() => Some(value),
        _ => None,
    })
}

/// Every named property of the definitions is the same in GetProps and in the CopyTo stream. A value too big for
/// GetProps (a client opens a stream for it) is taken from the stream.
async fn same_in_get_props_and_copy_to(ol: &mut Ol<'_>, folder: i64, item: i64, defs: &[&NamedDef]) -> Vec<Cell> {
    const EC_OUT_OF_MEMORY: u32 = 0x8007_000E;
    let tags = resolve(ol, defs).await;
    assert!(tags.iter().all(|t| t.id() != 0), "the names are registered: {tags:?}");
    let mut row = message_props(ol, folder, item, &tags).await;
    let toks = copy_to(ol, folder, item).await;
    for (d, c) in defs.iter().zip(row.iter_mut()) {
        match c {
            Cell::Value(v) => assert_eq!(streamed(&toks, d), Some(&*v), "{} in CopyTo", d.name.unwrap_or_default()),
            Cell::Error(EC_OUT_OF_MEMORY) => *c = Cell::Value(streamed(&toks, d).expect("the big value is in CopyTo").clone()),
            other => assert!(streamed(&toks, d).is_none(), "{} is only in CopyTo (GetProps: {other:?})", d.name.unwrap_or_default()),
        }
    }
    row
}

#[tokio::test]
async fn a_task_written_outside_mapi_has_its_names_and_status_in_getprops_table_and_copy_to() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let start = Utc.with_ymd_and_hms(2027, 3, 1, 8, 0, 0).unwrap();
    let due = Utc.with_ymd_and_hms(2027, 3, 5, 8, 0, 0).unwrap();
    let mut t = Task { subject: "Write report".into(), start: Some(start), due: Some(due), reminder: Some(due), actual_work: Some(30), total_work: Some(120), change_count: 3, ..Default::default() };
    t.extra.insert("ewsStatus".into(), json!("WaitingOnOthers"));
    t.extra.insert("ewsPercentComplete".into(), json!(40));
    let (folder, it) = create(&e, FolderRole::Tasks, "IPM.Task", "Write report", t.to_props(), vec![]).await;
    let defs: [&NamedDef; 11] = [
        &nd::LID_TASK_START_DATE,
        &nd::LID_TASK_DUE_DATE,
        &nd::LID_COMMON_START,
        &nd::LID_COMMON_END,
        &nd::LID_TASK_STATUS,
        &nd::LID_PERCENT_COMPLETE,
        &nd::LID_TASK_COMPLETE,
        &nd::LID_TASK_ACTUAL_EFFORT,
        &nd::LID_TASK_ESTIMATED_EFFORT,
        &nd::LID_TASK_VERSION,
        &nd::LID_REMINDER_SET,
    ];
    let row = same_in_get_props_and_copy_to(&mut ol, folder, it.id, &defs).await;
    let filetime = |d| PropValue::SysTime(crate::pv::filetime(d));
    assert_eq!(val(&row[0]), &filetime(start));
    assert_eq!(val(&row[1]), &filetime(due));
    assert_eq!(val(&row[2]), &filetime(start), "PidLidCommonStart");
    assert_eq!(val(&row[3]), &filetime(due), "PidLidCommonEnd");
    assert_eq!(val(&row[4]), &PropValue::I32(3), "WaitingOnOthers");
    assert_eq!(val(&row[5]), &PropValue::F64(0.4));
    assert_eq!(val(&row[6]), &PropValue::Bool(false));
    assert_eq!(val(&row[7]), &PropValue::I32(30));
    assert_eq!(val(&row[8]), &PropValue::I32(120));
    assert_eq!(val(&row[9]), &PropValue::I32(3));
    assert_eq!(val(&row[10]), &PropValue::Bool(true));
    // The same values as a column of the contents table.
    let tags = resolve(&mut ol, &[&nd::LID_TASK_STATUS, &nd::LID_TASK_DUE_DATE]).await;
    let row = table_row(&mut ol, folder, &tags).await;
    assert_eq!(val(&row[0]), &PropValue::I32(3));
    assert_eq!(val(&row[1]), &filetime(due));
}

#[tokio::test]
async fn a_completed_task_reads_complete_with_its_reminder_off() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let done = Utc.with_ymd_and_hms(2027, 3, 4, 0, 0, 0).unwrap();
    let t = Task { subject: "Done".into(), complete: true, completed_at: Some(done), reminder: Some(done), reminder_off: true, ..Default::default() };
    let (folder, it) = create(&e, FolderRole::Tasks, "IPM.Task", "Done", t.to_props(), vec![]).await;
    let defs: [&NamedDef; 5] = [&nd::LID_TASK_STATUS, &nd::LID_PERCENT_COMPLETE, &nd::LID_TASK_COMPLETE, &nd::LID_TASK_DATE_COMPLETED, &nd::LID_REMINDER_SET];
    let row = same_in_get_props_and_copy_to(&mut ol, folder, it.id, &defs).await;
    assert_eq!(val(&row[0]), &PropValue::I32(2));
    assert_eq!(val(&row[1]), &PropValue::F64(1.0));
    assert_eq!(val(&row[2]), &PropValue::Bool(true));
    assert_eq!(val(&row[3]), &PropValue::SysTime(crate::pv::filetime(done)));
    assert_eq!(val(&row[4]), &PropValue::Bool(false), "completing a task writes ReminderIsSet false");
}

#[tokio::test]
async fn a_task_status_written_by_a_client_is_kept() {
    // The status of an unfinished task (in progress, waiting, deferred) and its percentage are the model's, as EWS has them.
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let (folder, it) = create(&e, FolderRole::Tasks, "IPM.Task", "Plan", Task { subject: "Plan".into(), ..Default::default() }.to_props(), vec![]).await;
    let tags = resolve(&mut ol, &[&nd::LID_TASK_STATUS, &nd::LID_PERCENT_COMPLETE, &nd::LID_TASK_ACTUAL_EFFORT]).await;
    let fid = fid_for_folder_row(folder);
    let mut req = open_folder(0, 1, fid);
    req.extend(open_message_mode(0, 2, fid, mid_for_item_row(it.id), 1));
    req.extend(set_props(2, &[(tags[0], PropValue::I32(4)), (tags[1], PropValue::F64(0.25)), (tags[2], PropValue::I32(15))]));
    req.extend(save_changes(3, 2));
    let out = ol.exec(req).await;
    assert!(out.windows(2).any(|p| p == [id::SAVE_CHANGES_MESSAGE, 3]));
    let back = message_props(&mut ol, folder, it.id, &tags).await;
    assert_eq!(val(&back[0]), &PropValue::I32(4));
    assert_eq!(val(&back[1]), &PropValue::F64(0.25));
    assert_eq!(val(&back[2]), &PropValue::I32(15));
    let acct = account_id(&e, ALICE).await;
    let stored = Task::from_props(&e.state.store.item(acct, it.id).await.unwrap().props);
    assert_eq!(stored.extra.get("ewsStatus"), Some(&json!("Deferred")));
    assert_eq!(stored.actual_work, Some(15));
}

#[tokio::test]
async fn a_contact_written_outside_mapi_has_its_email_slots_and_children() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mut c = Contact { file_as: "Doe, Jane".into(), display_name: "Jane Doe".into(), given_name: "Jane".into(), surname: "Doe".into(), ..Default::default() };
    c.emails.insert("EmailAddress1".into(), "jane@example.test".into());
    c.emails.insert("EmailAddress2".into(), "jd@example.org".into());
    c.im.insert("ImAddress1".into(), "jane@im.test".into());
    c.children = vec!["Sam".into(), "Max".into()];
    let (folder, it) = create(&e, FolderRole::Contacts, "IPM.Contact", "Jane Doe", c.to_props(), vec![]).await;
    let defs: [&NamedDef; 8] = [
        &nd::LID_FILE_UNDER,
        &nd::LID_EMAIL1_EMAIL_ADDRESS,
        &nd::LID_EMAIL1_ADDRESS_TYPE,
        &nd::LID_EMAIL2_EMAIL_ADDRESS,
        &nd::LID_EMAIL2_ADDRESS_TYPE,
        &nd::LID_EMAIL2_DISPLAY_NAME,
        &nd::LID_EMAIL3_EMAIL_ADDRESS,
        &nd::LID_INSTANT_MESSAGING_ADDRESS,
    ];
    let row = same_in_get_props_and_copy_to(&mut ol, folder, it.id, &defs).await;
    assert_eq!(text(&row[0]), "Doe, Jane");
    assert_eq!(text(&row[1]), "jane@example.test");
    assert_eq!(text(&row[2]), "SMTP");
    assert_eq!(text(&row[3]), "jd@example.org");
    assert_eq!(text(&row[4]), "SMTP");
    assert_eq!(text(&row[5]), "jd@example.org");
    assert!(matches!(row[6], Cell::Error(_)), "no third address: {:?}", row[6]);
    assert_eq!(text(&row[7]), "jane@im.test");
    let children = message_props(&mut ol, folder, it.id, &[crate::ptags::CHILDRENS_NAMES]).await;
    assert_eq!(val(&children[0]), &PropValue::MvUnicode(vec!["Sam".into(), "Max".into()]));
    // A named column of the contents table.
    let tags = resolve(&mut ol, &[&nd::LID_EMAIL2_EMAIL_ADDRESS]).await;
    assert_eq!(text(&table_row(&mut ol, folder, &tags).await[0]), "jd@example.org");
}

#[tokio::test]
async fn a_note_written_outside_mapi_registers_its_category_name() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let n = Note { subject: "Remember".into(), categories: vec!["Red".into()], ..Default::default() };
    let (folder, it) = create(&e, FolderRole::Notes, "IPM.StickyNote", "Remember", n.to_props(), vec!["Red".into()]).await;
    let row = message_props(&mut ol, folder, it.id, &[crate::ptags::SUBJECT]).await;
    assert_eq!(text(&row[0]), "Remember");
    let acct = account_id(&e, ALICE).await;
    let names = e.state.store.named_properties(acct).await.unwrap();
    assert!(names.iter().any(|(_, k)| *k == nd::NAME_KEYWORDS.key()), "the Keywords name is registered: {names:?}");
}

#[tokio::test]
async fn a_distribution_list_written_by_ews_has_members_checksum_and_name() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let props = json!({"display_name": "Team", "file_as": "Team", "members": [
        {"name": "Bob", "email": "bob@example.test", "routing_type": "SMTP", "mailbox_type": "Mailbox"},
        {"name": "", "email": "carol@example.org", "routing_type": "SMTP", "mailbox_type": "OneOff"}]});
    let (folder, it) = create(&e, FolderRole::Contacts, "IPM.DistList", "Team", props, vec![]).await;
    let defs: [&NamedDef; 5] = [&nd::LID_DISTRIBUTION_LIST_NAME, &nd::LID_DISTRIBUTION_LIST_MEMBERS, &nd::LID_DISTRIBUTION_LIST_ONE_OFF_MEMBERS, &nd::LID_DISTRIBUTION_LIST_CHECKSUM, &nd::LID_FILE_UNDER];
    let row = same_in_get_props_and_copy_to(&mut ol, folder, it.id, &defs).await;
    assert_eq!(text(&row[0]), "Team");
    let PropValue::MvBinary(members) = val(&row[1]) else { panic!("{:?}", row[1]) };
    assert_eq!(members.len(), 2);
    assert_eq!(crate::pv::parse_one_off(&members[0]).unwrap(), ("Bob".into(), "SMTP".into(), "bob@example.test".into()));
    assert_eq!(crate::pv::parse_one_off(&members[1]).unwrap().2, "carol@example.org");
    assert_eq!(val(&row[2]), val(&row[1]));
    let sum = members.iter().fold(0u32, |crc, m| crate::view::compute_crc(crc, m));
    assert_eq!(val(&row[3]), &PropValue::I32(sum as i32), "ComputeCRC chained over the member entry ids");
    assert_eq!(text(&row[4]), "Team");
}

#[tokio::test]
async fn a_large_distribution_list_goes_to_the_stream_with_the_legacy_fake_entry() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let members: Vec<Value> = (0..400).map(|i| json!({"name": format!("Member number {i}"), "email": format!("member{i}@example.test")})).collect();
    let (folder, it) = create(&e, FolderRole::Contacts, "IPM.DistList", "Big", json!({"display_name": "Big", "members": members}), vec![]).await;
    let defs: [&NamedDef; 3] = [&nd::LID_DISTRIBUTION_LIST_STREAM, &nd::LID_DISTRIBUTION_LIST_MEMBERS, &nd::LID_DISTRIBUTION_LIST_CHECKSUM];
    let row = same_in_get_props_and_copy_to(&mut ol, folder, it.id, &defs).await;
    let PropValue::Binary(stream) = val(&row[0]) else { panic!("{:?}", row[0]) };
    assert_eq!(&stream[..4], &[1, 0, 0, 0], "version 1.0");
    assert_eq!(i32::from_le_bytes(stream[12..16].try_into().unwrap()), 400, "member count");
    let PropValue::MvBinary(fake) = val(&row[1]) else { panic!() };
    assert_eq!(fake.len(), 1);
    assert!(crate::pv::parse_one_off(&fake[0]).unwrap().0.starts_with("This group contains more members"));
}

#[tokio::test]
async fn a_meeting_message_has_its_calendar_properties_and_names() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let goid = ex_cal::goid::GlobalObjectId::from_uid("planning@example.test");
    let start = Utc.with_ymd_and_hms(2027, 4, 1, 9, 0, 0).unwrap();
    let info = MeetingInfo {
        global_object_id: goid.to_base64(),
        clean_global_object_id: goid.clean().to_base64(),
        meeting_type: 1,
        start_whole: Some(start),
        end_whole: Some(start + chrono::Duration::hours(1)),
        location: "Room 4".into(),
        appointment_sequence: 2,
        ..Default::default()
    };
    let raw = mail("Carol <carol@example.test>", ALICE, "Planning", "Agenda");
    let it = e.state.store.create_message(acct, inbox, NewMessage { item_class: "IPM.Schedule.Meeting.Request".into(), raw: Some(raw), props: json!({"meeting": info}), ..Default::default() }).await.unwrap();
    let defs: [&NamedDef; 6] = [&nd::LID_GLOBAL_OBJECT_ID, &nd::LID_CLEAN_GLOBAL_OBJECT_ID, &nd::LID_MEETING_TYPE, &nd::LID_APPOINTMENT_START_WHOLE, &nd::LID_LOCATION, &nd::LID_APPOINTMENT_SEQUENCE];
    let row = same_in_get_props_and_copy_to(&mut ol, inbox, it.id, &defs).await;
    assert_eq!(val(&row[0]), &PropValue::Binary(goid.to_bytes()));
    assert_eq!(val(&row[1]), &PropValue::Binary(goid.clean().to_bytes()));
    assert_eq!(val(&row[2]), &PropValue::I32(1));
    assert_eq!(val(&row[3]), &PropValue::SysTime(crate::pv::filetime(start)));
    assert_eq!(text(&row[4]), "Room 4");
    assert_eq!(val(&row[5]), &PropValue::I32(2));
}

#[tokio::test]
async fn a_task_has_its_recurrence_blob_and_recurring_flags_and_a_client_value_wins() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let start = Utc.with_ymd_and_hms(2027, 3, 1, 8, 0, 0).unwrap();
    let rec = ex_pim::Recurrence { pattern: ex_pim::RecurrencePattern::Daily, interval: 3, range: ex_pim::RecurrenceRange::Count { occurrences: 4 }, first_day_of_week: None };
    let t = Task { subject: "Water plants".into(), start: Some(start), due: Some(start), recurrence: Some(rec), ..Default::default() };
    let (folder, it) = create(&e, FolderRole::Tasks, "IPM.Task", "Water plants", t.to_props(), vec![]).await;
    let defs: [&NamedDef; 4] = [&nd::LID_TASK_F_RECURRING, &nd::LID_IS_RECURRING, &nd::LID_TASK_RECURRENCE, &nd::LID_TASK_DEAD_OCCURRENCE];
    let row = same_in_get_props_and_copy_to(&mut ol, folder, it.id, &defs).await;
    assert_eq!(val(&row[0]), &PropValue::Bool(true), "IsTaskRecurring");
    assert_eq!(val(&row[1]), &PropValue::Bool(true), "IsRecurring");
    assert_eq!(val(&row[3]), &PropValue::Bool(false), "IsOneOff");
    let PropValue::Binary(blob) = val(&row[2]) else { panic!("{:?}", row[2]) };
    // The primary blob only (`ToByteArray(generatePrimaryBlobOnly: true)`): it ends with the start and end offset.
    let back = ex_cal::mapi_recur::Blob::parse(blob).expect("the blob parses");
    assert_eq!(back.start_date, chrono::NaiveDate::from_ymd_opt(2027, 3, 1).unwrap());
    assert_eq!(back.range, ex_cal::mapi_recur::Range::Numbered(4));
    assert!(matches!(back.pattern, ex_cal::mapi_recur::Pattern::Daily { interval: 3 }));
    assert_eq!(back.start_offset, 8 * 60);
    assert_eq!(back.end_offset, 8 * 60);
    assert_eq!(blob.len(), 66, "the primary part only: no exception info");

    // A task that does not recur: IsTaskRecurring false (`Task.CreateInternal`), no blob.
    let (folder2, plain) = create(&e, FolderRole::Tasks, "IPM.Task", "Plain", Task { subject: "Plain".into(), ..Default::default() }.to_props(), vec![]).await;
    let row = same_in_get_props_and_copy_to(&mut ol, folder2, plain.id, &defs).await;
    assert_eq!(val(&row[0]), &PropValue::Bool(false));
    assert_eq!(val(&row[1]), &PropValue::Bool(false));
    assert!(matches!(row[2], Cell::Error(_)), "{:?}", row[2]);
    // A value the client wrote itself is kept over the default.
    let tags = resolve(&mut ol, &defs[..1]).await;
    let fid = fid_for_folder_row(folder2);
    let mut req = open_folder(0, 1, fid);
    req.extend(open_message_mode(0, 2, fid, mid_for_item_row(plain.id), 1));
    req.extend(set_props(2, &[(tags[0], PropValue::Bool(true))]));
    req.extend(save_changes(3, 2));
    ol.exec(req).await;
    let back = message_props(&mut ol, folder2, plain.id, &tags).await;
    assert_eq!(val(&back[0]), &PropValue::Bool(true), "the client's value wins");
}

#[tokio::test]
async fn a_regenerating_weekly_task_writes_the_regenerating_pattern() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let start = Utc.with_ymd_and_hms(2027, 3, 1, 0, 0, 0).unwrap();
    let rec = ex_pim::Recurrence { pattern: ex_pim::RecurrencePattern::Weekly { days: vec![ex_pim::Weekday::Monday] }, interval: 2, range: Default::default(), first_day_of_week: None };
    let t = Task { subject: "Regen".into(), start: Some(start), due: Some(start), recurrence: Some(rec), regenerate: true, ..Default::default() };
    let (folder, it) = create(&e, FolderRole::Tasks, "IPM.Task", "Regen", t.to_props(), vec![]).await;
    let row = same_in_get_props_and_copy_to(&mut ol, folder, it.id, &[&nd::LID_TASK_RECURRENCE]).await;
    let PropValue::Binary(blob) = val(&row[0]) else { panic!() };
    // The weekly group, type 0 (minute), regenerating flag 1, a period of two weeks in minutes (`WeeklyRegeneratingPattern`).
    assert_eq!(i16::from_le_bytes(blob[4..6].try_into().unwrap()), 0x200B, "weekly group");
    assert_eq!(i16::from_le_bytes(blob[6..8].try_into().unwrap()), 0, "minute type");
    assert_eq!(i32::from_le_bytes(blob[14..18].try_into().unwrap()), 2 * 7 * 1440);
    assert_eq!(i32::from_le_bytes(blob[18..22].try_into().unwrap()), 1, "regenerating");
}

#[tokio::test]
async fn a_contact_has_its_photo_as_an_attachment_and_its_email_original_entry_ids() {
    use base64::Engine as _;
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
    let mut c = Contact { file_as: "Doe, Jane".into(), display_name: "Jane Doe".into(), ..Default::default() };
    c.emails.insert("EmailAddress1".into(), "jane@example.test".into());
    c.picture = Some(base64::engine::general_purpose::STANDARD.encode(png));
    c.extra.insert("FileAsMapping".into(), json!("LastCommaFirst"));
    let (folder, it) = create(&e, FolderRole::Contacts, "IPM.Contact", "Jane Doe", c.to_props(), vec![]).await;
    let defs: [&NamedDef; 3] = [&nd::LID_HAS_PICTURE, &nd::LID_EMAIL1_ORIGINAL_ENTRY_ID, &nd::LID_FILE_UNDER_ID];
    let row = same_in_get_props_and_copy_to(&mut ol, folder, it.id, &defs).await;
    assert_eq!(val(&row[0]), &PropValue::Bool(true));
    let PropValue::Binary(entry) = val(&row[1]) else { panic!() };
    assert_eq!(crate::pv::parse_one_off(entry).unwrap(), ("jane@example.test".into(), "SMTP".into(), "jane@example.test".into()));
    assert_eq!(val(&row[2]), &PropValue::I32(32791), "LastCommaFirst");

    // PidTagHasAttachments and the attachment table list the photo.
    let fid = fid_for_folder_row(folder);
    let mut req = open_folder(0, 1, fid);
    req.extend(open_message(0, 2, fid, mid_for_item_row(it.id)));
    req.extend(get_props(2, &[crate::ptags::HAS_ATTACHMENTS]));
    let out = ol.exec(req).await;
    let at = out.windows(2).rposition(|p| p == [id::GET_PROPERTIES_SPECIFIC, 2]).unwrap();
    let mut r = Reader::new(&out[at..]);
    let mut rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    let cells = read_row(&mut rsp.r, &[crate::ptags::HAS_ATTACHMENTS], crate::props::Style::Rop).unwrap();
    assert_eq!(val(&cells[0]), &PropValue::Bool(true));
    let mut w = Writer::new();
    hdr(&mut w, id::GET_ATTACHMENT_TABLE, 2, Some(3));
    w.u8(0);
    ol.exec(w.into_vec()).await;
    let cols = [PropTag::new(0x3001, crate::props::pt::UNICODE), PropTag::new(0x370E, crate::props::pt::UNICODE), PropTag::new(0x7FFF, crate::props::pt::BOOLEAN), PropTag::new(0x0E20, crate::props::pt::LONG)];
    let mut req = set_columns(3, &cols);
    req.extend(query_rows(3, true, 10));
    let out = ol.exec(req).await;
    let (_, rows) = parse_rows(&out[out.iter().position(|b| *b == id::QUERY_ROWS).unwrap()..], &cols);
    assert_eq!(rows.len(), 1);
    assert_eq!(text(&rows[0][0]), "ContactPicture.jpg");
    assert_eq!(text(&rows[0][1]), "image/png");
    assert_eq!(val(&rows[0][2]), &PropValue::Bool(true), "PidTagAttachmentContactPhoto");
    assert_eq!(val(&rows[0][3]), &PropValue::I32(png.len() as i32));
    // The transfer of the message carries the attachment with the photo flag.
    let toks = copy_to(&mut ol, folder, it.id).await;
    assert!(toks.iter().any(|t| matches!(t, Tok::Prop { value: PropValue::Bool(true), name: None, tag, .. } if tag.id() == 0x7FFF)), "the photo flag is in CopyTo");

    // A contact without a photo has no HasPicture and no attachment.
    let (folder2, plain) = create(&e, FolderRole::Contacts, "IPM.Contact", "No Photo", Contact { display_name: "No Photo".into(), ..Default::default() }.to_props(), vec![]).await;
    let tags = resolve(&mut ol, &[&nd::LID_HAS_PICTURE]).await;
    assert!(matches!(message_props(&mut ol, folder2, plain.id, &tags).await[0], Cell::Error(_)));
}

#[tokio::test]
async fn a_distribution_list_member_that_is_a_contact_has_a_store_linked_entry_id() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mut c = Contact { display_name: "Bob".into(), ..Default::default() };
    c.emails.insert("EmailAddress1".into(), "bob@example.test".into());
    let (folder, contact) = create(&e, FolderRole::Contacts, "IPM.Contact", "Bob", c.to_props(), vec![]).await;
    let props = json!({"display_name": "Team", "file_as": "Team", "members": [
        {"name": "Bob", "email": "bob@example.test", "routing_type": "SMTP", "mailbox_type": "Contact", "contact_item": contact.id},
        {"name": "Carol", "email": "carol@example.org", "routing_type": "SMTP", "mailbox_type": "OneOff"}]});
    let (dl_folder, dl) = create(&e, FolderRole::Contacts, "IPM.DistList", "Team", props, vec![]).await;
    assert_eq!(folder, dl_folder);
    let defs: [&NamedDef; 3] = [&nd::LID_DISTRIBUTION_LIST_MEMBERS, &nd::LID_DISTRIBUTION_LIST_ONE_OFF_MEMBERS, &nd::LID_DISTRIBUTION_LIST_CHECKSUM];
    let row = same_in_get_props_and_copy_to(&mut ol, dl_folder, dl.id, &defs).await;
    let (PropValue::MvBinary(main), PropValue::MvBinary(one_off)) = (val(&row[0]), val(&row[1])) else { panic!() };
    // The Windows Address Book envelope: header, provider, ContactPerson | EmailIndex1 | Outlook, then the contact's entry id.
    let acct = account_id(&e, ALICE).await;
    let expect_id = crate::ids::MailboxIdentity::new(acct, ALICE, "Alice", "mail.example.test").message_entry_id(fid_for_folder_row(folder), mid_for_item_row(contact.id));
    assert_eq!(main[0][..4], [0, 0, 0, 0]);
    assert_eq!(main[0][4..20], [0xC0, 0x91, 0xAD, 0xD3, 0x51, 0x9D, 0xCF, 0x11, 0xA4, 0xA9, 0x00, 0xAA, 0x00, 0x47, 0xFA, 0xA4]);
    assert_eq!(main[0][20], 0xC3);
    assert_eq!(main[0][21..], expect_id[..]);
    assert_eq!(expect_id.len(), 70);
    assert_eq!(crate::pv::parse_one_off(&main[1]).unwrap().2, "carol@example.org", "a one-off member keeps its one-off entry id");
    assert_eq!(crate::pv::parse_one_off(&one_off[0]).unwrap(), ("Bob".into(), "SMTP".into(), "bob@example.test".into()));
    let sum = main.iter().fold(0u32, |crc, m| crate::view::compute_crc(crc, m));
    assert_eq!(val(&row[2]), &PropValue::I32(sum as i32), "the checksum covers the main entry ids");
}
