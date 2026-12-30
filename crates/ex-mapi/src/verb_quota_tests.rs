//! Reply/forward state and the logon quota report over MAPI/HTTP.

use crate::ptags as t;
use crate::scenario_tests::{ALICE, Ol, account_id, contents_table, get_props, inbox_row, open_folder, open_message_mode, parse_rows, query_rows, save_changes, seed_inbox, set_columns, set_props, text, val};
use crate::tests::env;
use crate::{
    ids::mid_for_item_row,
    props::{Cell, PropValue, Style, read_row},
    ropids as id,
    scenario_tests::Rsp,
    wire::Reader,
};
use chrono::{TimeZone, Utc};

/// Outlook marks the original of a reply with `PidTagLastVerbExecuted` / `PidTagLastVerbExecutionTime` (and the icon).
/// Exchange keeps them as plain message properties, so the values (103 reply all, the time) reach EWS and ActiveSync
/// through `Store::last_verb`, and a verb set through the store is what MAPI reads back.
#[tokio::test]
async fn outlook_last_verb_is_stored_and_shared() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let ids = seed_inbox(&e, acct).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let when = Utc.with_ymd_and_hms(2026, 12, 7, 9, 30, 0).unwrap();
    let mut req = open_message_mode(0, 1, ol.inbox(), mid_for_item_row(ids[0]), 1);
    req.extend(set_props(
        1,
        &[
            (t::LAST_VERB_EXECUTED, PropValue::I32(103)),
            (t::LAST_VERB_EXECUTION_TIME, PropValue::SysTime(crate::pv::filetime(when))),
        ],
    ));
    req.extend(save_changes(1, 1));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_MESSAGE).code, 0);

    let (verb, at) = e.state.store.last_verb(acct, ids[0]).await.unwrap().expect("verb stored");
    assert_eq!(verb, 103);
    assert_eq!(at, Some(when));

    // And the other way round: a verb recorded by EWS / ActiveSync is what MAPI reads.
    let at2 = Utc.with_ymd_and_hms(2026, 12, 8, 10, 0, 0).unwrap();
    e.state.store.set_last_verb(acct, ids[1], 104, at2).await.unwrap();
    let tags = [t::LAST_VERB_EXECUTED, t::LAST_VERB_EXECUTION_TIME];
    let mut req = open_message_mode(0, 2, ol.inbox(), mid_for_item_row(ids[1]), 0);
    req.extend(get_props(2, &tags));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_MESSAGE).code, 0);
    let pos = out.iter().position(|b| *b == id::GET_PROPERTIES_SPECIFIC).expect("GetProps response");
    let mut r = Reader::new(&out[pos..]);
    let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
    let mut b = rsp.r;
    let row = read_row(&mut b, &tags, Style::Rop).unwrap();
    assert!(matches!(&row[0], Cell::Value(PropValue::I32(104))), "{row:?}");
    assert!(matches!(&row[1], Cell::Value(PropValue::SysTime(f)) if *f == crate::pv::filetime(at2)), "{row:?}");

    // A forward recorded through the store (EWS, ActiveSync) also carries the Answered flag: icon 262 and verb 104 still
    // show in the contents table (the `ReplyForwardStatus` icon of `ForwardCreation`).
    let at3 = Utc.with_ymd_and_hms(2026, 12, 8, 11, 0, 0).unwrap();
    e.state.store.mark_answered(acct, ids[2], 104, at3).await.unwrap();
    let cols = [t::SUBJECT, t::ICON_INDEX, t::LAST_VERB_EXECUTED, t::LAST_VERB_EXECUTION_TIME];
    let mut req = open_folder(0, 3, ol.inbox());
    req.extend(contents_table(3, 4, 0));
    req.extend(set_columns(4, &cols));
    req.extend(query_rows(4, true, 50));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    Rsp::next(&mut r, id::OPEN_FOLDER);
    r.skip(2).unwrap();
    Rsp::next(&mut r, id::GET_CONTENTS_TABLE);
    r.skip(4).unwrap();
    Rsp::next(&mut r, id::SET_COLUMNS);
    r.skip(1).unwrap();
    let (_, rows) = parse_rows(r.rest(), &cols);
    let row = rows.iter().find(|r| text(&r[0]) == "Charlie report").expect("the forwarded message");
    assert_eq!(val(&row[1]), &PropValue::I32(262));
    assert_eq!(val(&row[2]), &PropValue::I32(104));
    assert_eq!(val(&row[3]), &PropValue::SysTime(crate::pv::filetime(at3)));
}

#[tokio::test]
async fn logon_sends_the_quota_warning() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    seed_inbox(&e, acct).await;
    let s = &e.state.store;
    s.set_attr(acct, "quota.use_database_defaults", "false", ex_store::Source::Local).await.unwrap();
    s.set_attr(acct, "quota.issue_warning", "10", ex_store::Source::Local).await.unwrap();
    let inbox = inbox_row(&e, acct).await;
    let before = s.items(acct, inbox).await.unwrap().len();
    let _ol = Ol::start(&e, ALICE).await;
    let items = s.items(acct, inbox).await.unwrap();
    assert_eq!(items.len(), before + 1);
    assert!(items.iter().any(|i| i.subject.to_lowercase().contains("mailbox is almost full")), "{:?}", items.iter().map(|i| &i.subject).collect::<Vec<_>>());
    // Not again within the interval.
    let _ol = Ol::start(&e, ALICE).await;
    assert_eq!(s.items(acct, inbox).await.unwrap().len(), before + 1);
}

/// The logon object's size limits are the mailbox's: its `MaxSendSize` / `MaxReceiveSize`, else the organization's, in KB
#[tokio::test]
async fn the_logon_reports_the_mailbox_s_size_limits() {
    use ex_directory::mailboxlimits::{MAX_RECEIVE, MAX_SEND};
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let tags = [t::MAXIMUM_SUBMIT_MESSAGE_SIZE, crate::props::PropTag::new(0x682D, crate::props::pt::LONG)];
    let sizes = || async {
        let mut ol = Ol::start(&e, ALICE).await;
        let out = ol.exec(get_props(0, &tags)).await;
        let mut r = Reader::new(&out);
        let mut b = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC).r;
        read_row(&mut b, &tags, Style::Rop).unwrap()
    };
    let kb = |row: &[Cell]| row.iter().map(|c| val(c).clone()).collect::<Vec<_>>();
    // The organization's 10 MB.
    assert_eq!(kb(&sizes().await), [PropValue::I32(10240), PropValue::I32(10240)]);
    e.state.store.set_attr(acct, MAX_SEND, "2097152", ex_store::Source::Local).await.unwrap();
    e.state.store.set_attr(acct, MAX_RECEIVE, "52428800", ex_store::Source::Local).await.unwrap();
    assert_eq!(kb(&sizes().await), [PropValue::I32(2048), PropValue::I32(51200)]);
}
