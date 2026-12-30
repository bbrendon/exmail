//! The state RopGetSearchCriteria reports across RopSetSearchCriteria with Stop and Restart.
//!

use crate::ids::fid_for_folder_row;
use crate::props::{PropTag, PropValue, pt};
use crate::restrict::Restriction;
use crate::ropids as id;
use crate::scenario_tests::{ALICE, Ol, Rsp, account_id, contents_table, create_message, get_props, hdr, inbox_row, open_folder, query_rows, save_changes, set_columns, set_props, sort_table};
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

/// Outlook's "Find more on the server" (captured from Outlook 16.0.20729): `SearchAllIndexedProps` contains the text, and the
/// class starts with one of the mail classes, over the whole mailbox.
#[tokio::test]
async fn a_full_text_search_folder_finds_words_in_every_part_of_a_message() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let store = &e.state.store;
    let inbox = inbox_row(&e, acct).await;
    let mail = |subject: &str, from: &str, cc: &str, body: &str| format!("From: {from}\r\nTo: Alice <alice@example.test>\r\nCc: {cc}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n").into_bytes();
    let put = async |raw: Vec<u8>, tags: &[String]| store.append_message(acct, inbox, &raw, ex_store::Flags::default(), tags, None).await.unwrap();
    put(mail("quarterly zzbudget", "Anna <anna@ext.test>", "Dan <dan@ext.test>", "the zzneedle numbers"), &["Zzred".to_owned()]).await;
    put(mail("other", "Peter <peter@ext.test>", "Eve <eve@ext.test>", "zzbudget of zzneedles"), &[]).await;
    let root = store.folder_by_role(acct, FolderRole::Root).await.unwrap().id;
    let top = fid_for_folder_row(store.folder_by_role(acct, FolderRole::MsgFolderRoot).await.unwrap().id);
    let search = fid_for_folder_row(store.create_search_folder(acct, root, "Found").await.unwrap().id);
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, search)).await;
    let content = |fuzzy: u32, id: u16, text: &str| Restriction::Content { fuzzy, tag: PropTag::new(id, pt::UNICODE), value: PropValue::Unicode(text.into()) };
    const SUB: u32 = 1 | 1 << 16;
    let cases = [
        (SUB, 0x0EAF, "zzneedle", 2),
        (SUB, 0x0EAF, "ZZNEEDLES", 1),
        (SUB, 0x0EAF, "needle", 0),
        (0, 0x0EAF, "zzneedle", 1),
        (SUB, 0x0EAF, "zzneedle zzbudget", 2),
        (SUB, 0x0EAF, "zznee quart", 1),
        (0, 0x0EAF, "zzneedle numbers", 1),
        (0, 0x0EAF, "numbers zzneedle", 0),
        (0x20, 0x0EAF, "zzneedle numbers", 1),
        (0x20, 0x0EAF, "numbers zzneedle", 0),
        (0x21, 0x0EAF, "zzneedle numb", 0),
        (0x21, 0x0EAF, "zzneedle", 0),
        (SUB, 0x0EAF, "zzred", 1),
        (SUB, 0x0EAF, "anna", 1),
        (SUB, 0x0EAC, "zzbudget", 1),
        (SUB, 0x0EAD, "zzbudget", 1),
        (SUB, 0x0EBE, "peter@ext.test", 1),
        (SUB, 0x0EB1, "eve", 1),
        (SUB, 0x0EB2, "alice", 2),
        (SUB, 0x0EB3, "dan", 1),
        (SUB, 0x0EB4, "dan", 0),
        (SUB, 0x0EAF, " .. ", 0),
    ];
    for indexed in [false, true] {
        if indexed {
            build_index(store).await;
        }
        for (fuzzy, tag, text, want) in &cases {
            let classes = Restriction::Or(vec![content(2 | 1 << 16, 0x001A, "IPM.Task"), content(2 | 1 << 16, 0x001A, "IPM.Note")]);
            // Outlook wraps the text in a count of 0xFFFFFFFF.
            let counted = Restriction::Count { count: u32::MAX, inner: Box::new(content(*fuzzy, *tag, text)) };
            for part in [content(*fuzzy, *tag, text), counted] {
                set_search(&mut ol, &Restriction::And(vec![part, classes.clone()]), top).await;
                assert_eq!(rows_of_search(&mut ol).await, *want, "{tag:04X} {text} (index: {indexed})");
            }
        }
    }
}

/// A full-text search keeps the 250 messages created last, or as many as its count says.
#[tokio::test]
async fn a_full_text_search_folder_stops_at_its_limit() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let store = &e.state.store;
    let inbox = inbox_row(&e, acct).await;
    for i in 0..260 {
        let raw = format!("From: a@ext.test\r\nSubject: {i}\r\n\r\nzzmany\r\n").into_bytes();
        store.append_message(acct, inbox, &raw, ex_store::Flags::default(), &[], None).await.unwrap();
    }
    let root = store.folder_by_role(acct, FolderRole::Root).await.unwrap().id;
    let row = store.create_search_folder(acct, root, "Found").await.unwrap().id;
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, fid_for_folder_row(row))).await;
    let text = Restriction::Content { fuzzy: 1 | 1 << 16, tag: PropTag::new(0x0EAF, pt::UNICODE), value: PropValue::Unicode("zzmany".into()) };
    for (count, want) in [(None, 250), (Some(u32::MAX), 250), (Some(0), 250), (Some(100), 100), (Some(255), 255), (Some(5000), 260)] {
        let r = count.map_or_else(|| text.clone(), |count| Restriction::Count { count, inner: Box::new(text.clone()) });
        set_search(&mut ol, &r, fid_for_folder_row(inbox)).await;
        assert_eq!(rows_of_search(&mut ol).await, want, "{count:?}");
    }
}

/// What a session hears when a search ends (order and content from the lab): no counts, "search complete" last, and the open
/// table changes only if messages were found. Outlook stayed at "Searching..." with a count of 0 and no table event.
#[tokio::test]
async fn the_end_of_a_search_is_announced_like_exchange() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let store = &e.state.store;
    let inbox = inbox_row(&e, acct).await;
    store.append_message(acct, inbox, b"From: a@ext.test\r\nSubject: x\r\n\r\nzzneedle\r\n", ex_store::Flags::default(), &[], None).await.unwrap();
    let root = store.folder_by_role(acct, FolderRole::Root).await.unwrap().id;
    let search = fid_for_folder_row(store.create_search_folder(acct, root, "Found").await.unwrap().id);
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, search)).await;
    // Object modified and search complete on the folder; the table (handle 4) reports by itself.
    let mut w = Writer::new();
    hdr(&mut w, id::REGISTER_NOTIFICATION, 1, Some(5));
    w.u16(0x90).u8(0);
    search.write(&mut w);
    w.u32(0).u32(0);
    ol.exec(w.into_vec()).await;
    ol.exec(contents_table(1, 4, 0)).await;
    let mut events = Vec::new();
    for (columns, word) in [(false, "zzneedle"), (true, "zzneedle"), (true, "zznone"), (true, "zzneedle")] {
        if columns {
            let mut w = Writer::new();
            hdr(&mut w, id::SET_COLUMNS, 4, None);
            w.u8(0).u16(1).u32(0x0037_001F);
            ol.exec(w.into_vec()).await;
        }
        let r = Restriction::Content { fuzzy: 1 | 1 << 16, tag: PropTag::new(0x0EAF, pt::UNICODE), value: PropValue::Unicode(word.into()) };
        let out = set_search(&mut ol, &r, fid_for_folder_row(inbox)).await;
        let mut r = Reader::new(&out[6..]);
        let mut heard = Vec::new();
        while !r.is_empty() {
            assert_eq!(r.u8().unwrap(), id::NOTIFY);
            r.bytes(5).unwrap();
            let flags = r.u16().unwrap();
            match flags {
                0x0100 => assert_eq!(r.u16().unwrap(), 1, "TableChanged"),
                0x0010 | 0x0080 => {
                    assert_eq!(r.bytes(8).unwrap(), search.to_wire());
                    if flags == 0x0010 {
                        assert_eq!(r.u16().unwrap(), 0, "no property tags");
                    }
                }
                other => panic!("event {other:04X}"),
            }
            heard.push(flags);
        }
        events.push(heard);
    }
    let found = [0x10, 0x10, 0x100, 0x10, 0x80].to_vec();
    let nothing = [0x10, 0x10, 0x10, 0x80].to_vec();
    assert_eq!(events, [nothing.clone(), found.clone(), nothing, found]);
}

/// A row of a search folder names the folder the message is in, and the table sorts by it: Outlook groups the results of "All
/// Outlook items" by folder, and showed none without the name. The message itself has and lists the name too (lab).
#[tokio::test]
async fn a_search_folder_row_names_the_folder_of_its_message() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let store = &e.state.store;
    let inbox = inbox_row(&e, acct).await;
    let top = store.folder_by_role(acct, FolderRole::MsgFolderRoot).await.unwrap().id;
    let deals = store.create_folder(acct, inbox, "Deals", "IPF.Note").await.unwrap().id;
    let mut ids = Vec::new();
    for folder in [inbox, deals] {
        ids.push(store.append_message(acct, folder, b"From: a@ext.test\r\nSubject: x\r\n\r\nzzneedle\r\n", ex_store::Flags::default(), &[], None).await.unwrap().id);
    }
    let root = store.folder_by_role(acct, FolderRole::Root).await.unwrap().id;
    let search = fid_for_folder_row(store.create_search_folder(acct, root, "Found").await.unwrap().id);
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, search)).await;
    let find = Restriction::Content { fuzzy: 1 | 1 << 16, tag: PropTag::new(0x0EAF, pt::UNICODE), value: PropValue::Unicode("zzneedle".into()) };
    set_search(&mut ol, &find, fid_for_folder_row(top)).await;
    let name = crate::ptags::PARENT_DISPLAY;
    let utf16 = |s: &str| s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    for (descending, want) in [(false, ["Deals", "Inbox"]), (true, ["Inbox", "Deals"])] {
        ol.exec(contents_table(1, 4, 0)).await;
        ol.exec(set_columns(4, &[name])).await;
        ol.exec(sort_table(4, name, descending)).await;
        let out = ol.exec(query_rows(4, true, 50)).await;
        // RopId, handle index, error code, origin and row count, then per row a zero flag and the value.
        let rows: Vec<u8> = want.iter().flat_map(|w| [vec![0], utf16(w)].concat()).collect();
        assert_eq!(out[7..9], [2, 0]);
        assert_eq!(out[9..], rows[..], "descending: {descending}");
    }
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_MESSAGE, 1, Some(5));
    w.u16(0x0FFF);
    fid_for_folder_row(deals).write(&mut w);
    w.u8(0);
    crate::ids::mid_for_item_row(ids[1]).write(&mut w);
    ol.exec(w.into_vec()).await;
    assert!(ol.exec(get_props(5, &[name])).await.ends_with(&utf16("Deals")));
    let mut w = Writer::new();
    hdr(&mut w, id::GET_PROPERTIES_LIST, 5, None);
    let listed = ol.exec(w.into_vec()).await;
    assert!(listed[8..].as_chunks::<4>().0.contains(&name.0.to_le_bytes()));
}

/// Sets the criteria of the search folder (handle 1) over `scope` and everything below it.
async fn set_search(ol: &mut Ol<'_>, r: &Restriction, scope: crate::ids::StoreId) -> Vec<u8> {
    let mut b = Writer::new();
    r.write(&mut b);
    let b = b.into_vec();
    let mut w = Writer::new();
    hdr(&mut w, id::SET_SEARCH_CRITERIA, 1, None);
    w.u16(b.len() as u16);
    w.bytes(&b);
    w.u16(1);
    scope.write(&mut w);
    w.u32(0x26);
    let out = ol.exec(w.into_vec()).await;
    assert_eq!(Rsp::next(&mut Reader::new(&out), id::SET_SEARCH_CRITERIA).code, 0);
    out
}

/// Builds the text index over the raw message (a superset of what the search looks at).
async fn build_index(store: &ex_store::Store) {
    fn text(subject: &str, from: &str, to: &str, raw: Option<&[u8]>) -> String {
        format!("{subject} {from} {to} {}", String::from_utf8_lossy(raw.unwrap_or_default())).to_lowercase()
    }
    store.enable_text_index(1, text).await.unwrap();
    let mut after = 0;
    while let (_, Some(last)) = store.index_pending(after, 100).await.unwrap() {
        after = last;
    }
}
