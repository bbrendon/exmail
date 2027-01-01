//! The state of a message that lives in the item row (flag, reply and forward marks) goes with every download, and a
//! message nobody flagged has no PidTagFlagStatus at all. A Cached Mode client replaces its copy with what it is
//! sent, and merges a flag it set offline against what GetPropertiesSpecific answers.

use super::*;

const FLAG_STATUS: PropTag = PropTag::new(0x1090, pt::LONG);

/// GetPropertiesSpecific of one property of the message: its value, `None` for ecNotFound.
async fn stored(c: &mut Cl<'_>, folder: StoreId, mid: StoreId, tag: PropTag) -> Option<PropValue> {
    c.ok(crate::scenario_tests::open_message(0, 6, folder, mid)).await;
    let out = c.exec(crate::scenario_tests::get_props(6, &[tag])).await;
    c.release(6).await;
    let mut r = Reader::new(&out[6..]);
    match r.u8().unwrap() {
        0 => Some(PropValue::read(&mut r, tag.ptype(), Style::Rop).unwrap()),
        _ => match r.u8().unwrap() {
            0 => Some(PropValue::read(&mut r, tag.ptype(), Style::Rop).unwrap()),
            _ => None,
        },
    }
}

/// The header of the one message a download of the folder sends.
async fn downloaded(c: &mut Cl<'_>, folder: StoreId) -> Vec<Tp> {
    let s = outlook_contents_download(c, folder).await;
    c.release(9).await;
    let mut changes = parse_stream(&s).changes;
    assert_eq!(changes.len(), 1);
    changes.remove(0).body
}

#[tokio::test]
async fn flag_and_reply_marks_set_by_another_client_are_downloaded() {
    let e = env().await;
    let store = &e.state.store;
    let acct = store.account_by_address(ALICE).await.unwrap().unwrap().id;
    let inbox = store.folder_by_role(acct, FolderRole::Inbox).await.unwrap().id;
    let fid = crate::ids::fid_for_folder_row(inbox);
    let row = store.append_message(acct, inbox, &mail("ZZ marks", "words"), Flags::SEEN, &[], None).await.unwrap().id;
    let mid = mid_for_item_row(row);
    let mut c = Cl::start(&e).await;
    let b = downloaded(&mut c, fid).await;
    for id in [0x1080, 0x1081, 0x1090] {
        assert_eq!(get(&b, id), None, "{id:04x}");
    }
    assert_eq!(stored(&mut c, fid, mid, FLAG_STATUS).await, None);
    // What EWS UpdateItem of item:Flag, and a reply sent from another client, leave in the item row.
    store.set_flags(acct, row, Flags::SEEN.with(Flags::FLAGGED).with(Flags::ANSWERED), Some(&["Blue".to_string()])).await.unwrap();
    let b = downloaded(&mut c, fid).await;
    assert_eq!(get(&b, 0x1090), Some(&PropValue::I32(2)));
    assert_eq!(get(&b, 0x1080), Some(&PropValue::I32(261)));
    assert_eq!(get(&b, 0x1081), Some(&PropValue::I32(102)));
    for id in [0x0E02, 0x0E03, 0x0E04] {
        assert_eq!(get(&b, id), None, "{id:04x}");
    }
    assert_eq!(stored(&mut c, fid, mid, FLAG_STATUS).await, Some(PropValue::I32(2)));
}

/// Flagged offline, changed by another client, online again: Outlook asks for the server's FlagStatus, and a message
/// the other client did not flag has none (the lab answers ecNotFound), so the client writes its own.
#[tokio::test]
async fn a_flag_set_offline_survives_a_change_made_on_the_server() {
    let e = env().await;
    let (mut m, acct, inbox, row, _) = delivered_message(&e).await;
    let store = &e.state.store;
    let fid = crate::ids::fid_for_folder_row(inbox);
    let mid = mid_for_item_row(row);
    store.set_flags(acct, row, Flags::default(), Some(&["Blue".to_string()])).await.unwrap();
    assert_eq!(stored(&mut m.c, fid, mid, FLAG_STATUS).await, None);
    m.c.ok(crate::scenario_tests::open_message_mode(0, 6, fid, mid, 1)).await;
    m.c.ok(crate::scenario_tests::set_props(6, &[(FLAG_STATUS, PropValue::I32(2))])).await;
    m.c.ok(vec![id::SAVE_CHANGES_MESSAGE, 0, 7, 6, 0x0A]).await;
    m.c.release(6).await;
    let item = store.item(acct, row).await.unwrap();
    assert!(item.flags.contains(Flags::FLAGGED));
    assert_eq!(item.keywords, ["Blue"]);
}

/// The same when the client uploads the message: a copy older than the server's change that holds the flag.
#[tokio::test]
async fn an_upload_with_a_flag_keeps_it_after_a_change_made_on_the_server() {
    let e = env().await;
    let (mut m, acct, inbox, row, got) = delivered_message(&e).await;
    let store = &e.state.store;
    let mut copy = held(&test_env(&e, acct).await, inbox, row).await;
    store.set_flags(acct, row, Flags::default(), Some(&["Blue".to_string()])).await.unwrap();
    copy.set((FLAG_STATUS, PropValue::I32(2)));
    let edit = m.change(&got, pv::filetime(chrono::Utc::now() + chrono::Duration::seconds(5)));
    assert_eq!(m.upload_held(&edit, &copy, true).await, (0, 0));
    assert!(store.item(acct, row).await.unwrap().flags.contains(Flags::FLAGGED));
}
