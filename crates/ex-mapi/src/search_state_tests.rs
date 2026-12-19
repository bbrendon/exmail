//! The state RopGetSearchCriteria reports across RopSetSearchCriteria with Stop and Restart.
//!

use crate::ids::fid_for_folder_row;
use crate::props::{PropTag, PropValue, pt};
use crate::ropids as id;
use crate::scenario_tests::{ALICE, Ol, Rsp, account_id, contents_table, create_message, hdr, inbox_row, open_folder, save_changes, set_props};
use crate::tests::env;
use crate::wire::{Reader, Writer};
use ex_store::FolderRole;

const RUNNING: u32 = 0x0000_0001;
const REBUILD: u32 = 0x0000_0002;
const STATIC: u32 = 0x0001_0000;

/// The number of rows of the search folder (handle 1) listed through a contents table.
async fn rows_of_search(ol: &mut Ol<'_>) -> u32 {
    let out = ol.exec(contents_table(1, 4, 0)).await;
    Rsp::next(&mut Reader::new(&out), id::GET_CONTENTS_TABLE).r.clone().u32().unwrap()
}

#[tokio::test]
async fn search_state_after_set_stop_and_restart() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox_id = inbox_row(&e, acct).await;
    let inbox = fid_for_folder_row(inbox_id);
    let root = e.state.store.folder_by_role(acct, FolderRole::Root).await.unwrap().id;
    let search = fid_for_folder_row(e.state.store.create_search_folder(acct, root, "Found").await.unwrap().id);
    // Handle 1: the search folder.
    ol.exec(open_folder(0, 1, search)).await;
    let set = |flags: u32, with_scope: bool| {
        let mut w = Writer::new();
        hdr(&mut w, id::SET_SEARCH_CRITERIA, 1, None);
        // No restriction: Exchange keeps RestrictionTrue.
        w.u16(0);
        if with_scope {
            w.u16(1);
            inbox.write(&mut w);
        } else {
            w.u16(0);
        }
        w.u32(flags);
        w.into_vec()
    };
    let get = || {
        let mut w = Writer::new();
        hdr(&mut w, id::GET_SEARCH_CRITERIA, 1, None);
        w.u8(1).u8(0).u8(0);
        w.into_vec()
    };
    let code_of = |out: &[u8], rop: u8| Rsp::next(&mut Reader::new(out), rop).code;
    let state_of = |out: &[u8]| -> u32 {
        let rsp = Rsp::next(&mut Reader::new(out), id::GET_SEARCH_CRITERIA);
        assert_eq!(rsp.code, 0);
        let mut b = rsp.r;
        // RestrictionDataSize and FolderIdCount (neither asked for), LogonId, then SearchFlags.
        assert_eq!(b.u16().unwrap(), 0);
        b.u8().unwrap();
        assert_eq!(b.u16().unwrap(), 0);
        b.u32().unwrap()
    };

    // Set (dynamic, background): the population is done at once and the search keeps running.
    assert_eq!(code_of(&ol.exec(set(0, true)).await, id::SET_SEARCH_CRITERIA), 0);
    let after_set = state_of(&ol.exec(get()).await);
    assert_eq!(after_set & (RUNNING | REBUILD | STATIC), RUNNING, "running, population finished, dynamic");
    let before = e.state.store.items(acct, inbox_id).await.unwrap().len() as u32;
    assert_eq!(rows_of_search(&mut ol).await, before);

    // Stop: static and no longer running.
    assert_eq!(code_of(&ol.exec(set(0x01, false)).await, id::SET_SEARCH_CRITERIA), 0);
    let stopped = state_of(&ol.exec(get()).await);
    assert_eq!(stopped & (RUNNING | REBUILD | STATIC), STATIC, "static, not running");
    // Stopping a search that is not running changes nothing.
    assert_eq!(code_of(&ol.exec(set(0x01, false)).await, id::SET_SEARCH_CRITERIA), 0);
    assert_eq!(state_of(&ol.exec(get()).await), stopped);

    // A message arrives in the scope: the stopped search keeps what it found.
    let mut req = open_folder(0, 2, inbox);
    req.extend(create_message(2, 3, inbox));
    req.extend(set_props(3, &[(PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode("IPM.Note".into())), (PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode("later".into()))]));
    req.extend(save_changes(4, 3));
    ol.exec(req).await;
    assert_eq!(e.state.store.items(acct, inbox_id).await.unwrap().len() as u32, before + 1);
    assert_eq!(rows_of_search(&mut ol).await, before, "a stopped search keeps its contents");

    // Restart: dynamic again (the Static bit differs), running, and the new message is there.
    assert_eq!(code_of(&ol.exec(set(0x02, false)).await, id::SET_SEARCH_CRITERIA), 0);
    let restarted = state_of(&ol.exec(get()).await);
    assert_eq!(restarted & (RUNNING | REBUILD | STATIC), RUNNING, "running and dynamic again");
    assert_eq!(rows_of_search(&mut ol).await, before + 1);
}
