//! The logon-object ROPs of `rop_logon_misc`, through real ROP buffers: spooler, transport, per-user information,
//! deferred action messages, owning servers and options data.

use crate::ics::{Idset, ReplGuidSets, write_replguid};
use crate::ids::{LongTermId, StoreId, fid_for_folder_row, mid_for_item_row};
use crate::props::{PropTag, PropValue, ec, pt};
use crate::ropids as id;
use crate::scenario_tests::{ALICE, Ol, Rsp, account_id, create_message, hdr, inbox_row, open_folder, save_changes, set_props, simple};
use crate::tests::env;
use crate::wire::{Reader, Writer};
use uuid::Uuid;

const NOT_IN_QUEUE: u32 = 0x8004_0601;
const CORRUPT_DATA: u32 = 0x8004_011B;

fn code(out: &[u8], rop: u8) -> u32 {
    Rsp::next(&mut Reader::new(out), rop).code
}

fn lock_req(mid: StoreId, state: u8) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SPOOLER_LOCK_MESSAGE, 0, None);
    mid.write(&mut w);
    w.u8(state);
    w.into_vec()
}

fn new_mail_req(folder: StoreId, mid: StoreId, class: &[u8], flags: u32) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::TRANSPORT_NEW_MAIL, 0, None);
    mid.write(&mut w);
    folder.write(&mut w);
    w.bytes(class).u8(0).u32(flags);
    w.into_vec()
}

/// One message made through ROPs in a folder; returns its MID.
async fn make_message(ol: &mut Ol<'_>, e: &crate::tests::Env, folder_row: i64, subject: &str) -> StoreId {
    let acct = account_id(e, ALICE).await;
    let fid = fid_for_folder_row(folder_row);
    let mut req = open_folder(0, 1, fid);
    req.extend(create_message(1, 2, fid));
    req.extend(set_props(2, &[(PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode("IPM.Note".into())), (PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode(subject.into()))]));
    req.extend(save_changes(3, 2));
    ol.exec(req).await;
    let items = e.state.store.items(acct, folder_row).await.unwrap();
    mid_for_item_row(items.iter().find(|i| i.subject == subject).unwrap().id)
}

#[tokio::test]
async fn spooler_lock_and_transport_new_mail_need_spooler_rights() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox_row = inbox_row(&e, acct).await;
    let inbox = fid_for_folder_row(inbox_row);
    let mid = make_message(&mut ol, &e, inbox_row, "queued").await;
    // MapiDisp validates before it checks the rights: a bad state or class is ecInvalidParam, a good request without
    // RopSetSpooler ecNotSupported.
    assert_eq!(code(&ol.exec(lock_req(mid, 3)).await, id::SPOOLER_LOCK_MESSAGE), ec::INVALID_PARAMETER);
    assert_eq!(code(&ol.exec(lock_req(mid, 0)).await, id::SPOOLER_LOCK_MESSAGE), ec::NOT_SUPPORTED);
    assert_eq!(code(&ol.exec(new_mail_req(inbox, mid, b"IPM..Note", 0)).await, id::TRANSPORT_NEW_MAIL), ec::INVALID_PARAMETER);
    assert_eq!(code(&ol.exec(new_mail_req(inbox, mid, b"IPM.Note", 0x4000)).await, id::TRANSPORT_NEW_MAIL), ec::INVALID_PARAMETER);
    assert_eq!(code(&ol.exec(new_mail_req(StoreId::new(1, 0), mid, b"IPM.Note", 0)).await, id::TRANSPORT_NEW_MAIL), ec::INVALID_PARAMETER);
    assert_eq!(code(&ol.exec(new_mail_req(inbox, mid, b"IPM.Note", 0)).await, id::TRANSPORT_NEW_MAIL), ec::NOT_SUPPORTED);
    // RopSetSpooler: the owner may.
    assert_eq!(code(&ol.exec(simple(id::SET_SPOOLER, 0, &[])).await, id::SET_SPOOLER), 0);
    assert_eq!(code(&ol.exec(new_mail_req(inbox, mid, b"IPM.Note", 0x1)).await, id::TRANSPORT_NEW_MAIL), 0);
    assert_eq!(code(&ol.exec(new_mail_req(inbox, mid_for_item_row(999_999), b"IPM.Note", 0)).await, id::TRANSPORT_NEW_MAIL), ec::NOT_FOUND);
    // A message that is in another folder is not found in this one.
    let drafts = fid_for_folder_row(e.state.store.folder_by_role(acct, ex_store::FolderRole::Drafts).await.unwrap().id);
    assert_eq!(code(&ol.exec(new_mail_req(drafts, mid, b"IPM.Note", 0)).await, id::TRANSPORT_NEW_MAIL), ec::NOT_FOUND);
}

#[tokio::test]
async fn spooler_locks_belong_to_the_mailbox_and_the_logon() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mid = make_message(&mut ol, &e, inbox_row(&e, acct).await, "locked").await;
    ol.exec(simple(id::SET_SPOOLER, 0, &[])).await;
    let lock = |s: u8| lock_req(mid, s);
    // Releasing what is not held is ecNotInQueue; a second lock of a held message too.
    assert_eq!(code(&ol.exec(lock(1)).await, id::SPOOLER_LOCK_MESSAGE), NOT_IN_QUEUE);
    assert_eq!(code(&ol.exec(lock(0)).await, id::SPOOLER_LOCK_MESSAGE), 0);
    assert_eq!(code(&ol.exec(lock(0)).await, id::SPOOLER_LOCK_MESSAGE), NOT_IN_QUEUE);
    // Another session of the mailbox cannot take it either, and cannot release it.
    let mut other = Ol::start(&e, ALICE).await;
    other.exec(simple(id::SET_SPOOLER, 0, &[])).await;
    assert_eq!(code(&other.exec(lock(0)).await, id::SPOOLER_LOCK_MESSAGE), NOT_IN_QUEUE);
    assert_eq!(code(&other.exec(lock(1)).await, id::SPOOLER_LOCK_MESSAGE), NOT_IN_QUEUE);
    assert_eq!(code(&ol.exec(lock(1)).await, id::SPOOLER_LOCK_MESSAGE), 0);
    assert_eq!(code(&other.exec(lock(0)).await, id::SPOOLER_LOCK_MESSAGE), 0);
    // Finished needs the message in the spooler queue search folder: exmail has none, and the lock goes anyway.
    assert_eq!(code(&other.exec(lock(2)).await, id::SPOOLER_LOCK_MESSAGE), NOT_IN_QUEUE);
    assert_eq!(code(&ol.exec(lock(0)).await, id::SPOOLER_LOCK_MESSAGE), 0);
}

#[tokio::test]
async fn private_logon_answers_the_public_folder_replica_rops_like_exchange() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox = ol.fids[4];
    // GetOwningServers is a public logon ROP: ecNotSupported on a mailbox. PublicFolderIsGhosted answers "not ghosted".
    let mut w = Writer::new();
    hdr(&mut w, id::GET_OWNING_SERVERS, 0, None);
    inbox.write(&mut w);
    assert_eq!(code(&ol.exec(w.into_vec()).await, id::GET_OWNING_SERVERS), ec::NOT_SUPPORTED);
    let mut w = Writer::new();
    hdr(&mut w, id::PUBLIC_FOLDER_IS_GHOSTED, 0, None);
    inbox.write(&mut w);
    let out = ol.exec(w.into_vec()).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::PUBLIC_FOLDER_IS_GHOSTED);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.u8().unwrap(), 0);
    assert_eq!(rsp.r.remaining(), 0);
    // A handle that is a folder, not the logon, is ecNotSupported (Downcast); an empty slot ecNullObject.
    let mut req = open_folder(0, 1, inbox);
    req.extend(simple(id::SET_TRANSPORT, 1, &[]));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_FOLDER).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::SET_TRANSPORT).code, ec::NOT_SUPPORTED);
    assert_eq!(code(&ol.exec(simple(id::SET_TRANSPORT, 9, &[])).await, id::SET_TRANSPORT), crate::rop::EC_NULL_OBJECT);
}

#[tokio::test]
async fn get_options_data_without_an_address_template_is_the_empty_options_info() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let req = |ty: &[u8], win32: bool| {
        let mut w = Writer::new();
        hdr(&mut w, id::GET_OPTIONS_DATA, 0, None);
        w.bytes(ty).u8(0).u8(u8::from(win32));
        w.into_vec()
    };
    assert_eq!(code(&ol.exec(req(b"SMTP", false)).await, id::GET_OPTIONS_DATA), ec::NOT_SUPPORTED);
    assert_eq!(code(&ol.exec(req(b"", true)).await, id::GET_OPTIONS_DATA), ec::INVALID_PARAMETER);
    let out = ol.exec(req(b"SMTP=x", true)).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_OPTIONS_DATA);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.u8().unwrap(), 1);
    // OptionsInfo: the 300 byte header, both table sizes zero; no help data; no help file name.
    let n = usize::from(rsp.r.u16().unwrap());
    assert_eq!(n, 300);
    assert!(rsp.r.bytes(n).unwrap().iter().all(|b| *b == 0));
    assert_eq!(rsp.r.u16().unwrap(), 0);
    assert_eq!(rsp.r.remaining(), 0);
}

#[tokio::test]
async fn update_deferred_action_messages_back_patches_the_dams_and_deletes_the_original() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox_row = inbox_row(&e, acct).await;
    let original = make_message(&mut ol, &e, inbox_row, "original").await;
    let server_id = ex_rules::props::ServerId { fid: fid_for_folder_row(inbox_row), mid: original, instance: 0 }.encode();
    let dam_folder = e.state.store.special_folder(acct, "deferredaction").await.unwrap().id;
    // The DAM Outlook makes in the Deferred Action folder: PidTagDamOriginalEntryId names the original.
    let dam = fid_for_folder_row(dam_folder);
    let mut req = open_folder(0, 1, dam);
    req.extend(create_message(1, 2, dam));
    req.extend(set_props(
        2,
        &[(PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode("IPM.Rule.Message".into())), (PropTag::new(0x6741, pt::SVREID), PropValue::ServerId(server_id.clone()))],
    ));
    req.extend(save_changes(3, 2));
    ol.exec(req).await;
    let dam_item = e.state.store.items(acct, dam_folder).await.unwrap().remove(0);
    let upd = |server: &[u8], client: &[u8]| {
        let mut w = Writer::new();
        hdr(&mut w, id::UPDATE_DEFERRED_ACTION_MESSAGES, 0, None);
        w.u16(server.len() as u16).bytes(server).u16(client.len() as u16).bytes(client);
        w.into_vec()
    };
    // A server id that is not a SvrEId is an error and deletes nothing.
    assert_eq!(code(&ol.exec(upd(&[1; 5], &[0, 1])).await, id::UPDATE_DEFERRED_ACTION_MESSAGES), crate::rop::EC_ERROR);
    assert!(e.state.store.items(acct, inbox_row).await.unwrap().iter().any(|i| i.subject == "original"));
    let overlay = crate::pv::from_blobs(&e.state.store.item_overlay(acct, dam_item.id).await.unwrap());
    assert!(!overlay.contains_key(&0x6646));
    // An empty client entry id is not null on the wire: CorruptData (ecError) in `CreateEntryIdFromForeignServerId`; the
    // `finally` block still deletes the original.
    let out = ol.exec(upd(&server_id, &[])).await;
    assert_eq!(code(&out, id::UPDATE_DEFERRED_ACTION_MESSAGES), crate::rop::EC_ERROR);
    assert!(e.state.store.items(acct, inbox_row).await.unwrap().iter().all(|i| i.subject != "original"));
    // With the client's id the DAM is back-patched.
    let original = make_message(&mut ol, &e, inbox_row, "original2").await;
    let server_id = ex_rules::props::ServerId { fid: fid_for_folder_row(inbox_row), mid: original, instance: 0 }.encode();
    let mut req = open_folder(0, 1, dam);
    req.extend(create_message(1, 2, dam));
    req.extend(set_props(
        2,
        &[(PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode("IPM.Rule.Message".into())), (PropTag::new(0x6741, pt::SVREID), PropValue::ServerId(server_id.clone()))],
    ));
    req.extend(save_changes(3, 2));
    ol.exec(req).await;
    let dams = e.state.store.items(acct, dam_folder).await.unwrap();
    let dam2 = dams.iter().find(|i| i.id != dam_item.id).unwrap();
    let client = [0u8, 7, 7, 7, 7];
    assert_eq!(code(&ol.exec(upd(&server_id, &client)).await, id::UPDATE_DEFERRED_ACTION_MESSAGES), 0);
    let overlay = crate::pv::from_blobs(&e.state.store.item_overlay(acct, dam2.id).await.unwrap());
    assert_eq!(overlay.get(&0x6646), Some(&PropValue::Binary(vec![7, 7, 7, 7])));
    assert_eq!(overlay.get(&0x6647), Some(&PropValue::Bool(true)));
    assert!(e.state.store.items(acct, inbox_row).await.unwrap().iter().all(|i| i.subject != "original2"));
}

fn idset_bytes(replica: Uuid, values: &[u64]) -> Vec<u8> {
    let mut sets = ReplGuidSets::new();
    sets.insert(replica, Idset::from_values(values.iter().copied()));
    write_replguid(&sets)
}

fn write_req(l: &LongTermId, finished: bool, offset: u32, data: &[u8], replica: Option<Uuid>) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::WRITE_PER_USER_INFORMATION, 0, None);
    l.write(&mut w);
    w.u8(u8::from(finished)).u32(offset).u16(data.len() as u16).bytes(data);
    if let Some(g) = replica {
        w.guid(&g);
    }
    w.into_vec()
}

fn read_req(l: &LongTermId, offset: u32, max: u16) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::READ_PER_USER_INFORMATION, 0, None);
    l.write(&mut w);
    w.u8(0).u32(offset).u16(max);
    w.into_vec()
}

#[tokio::test]
async fn per_user_information_is_written_in_chunks_and_read_back() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let replica = Uuid::new_v4();
    let folder = LongTermId { guid: Uuid::new_v4(), globcnt: 0x1234 };
    let other = LongTermId { guid: folder.guid, globcnt: 0x1235 };
    let data = idset_bytes(Uuid::new_v4(), &[1, 2, 3, 10]);
    let (a, b) = data.split_at(data.len() / 2);
    // Validation: an empty replica GUID at offset 0.
    assert_eq!(code(&ol.exec(write_req(&folder, false, 0, a, Some(Uuid::nil()))).await, id::WRITE_PER_USER_INFORMATION), ec::INVALID_PARAMETER);
    // A continuation without the start is ecError (the transfer is not at that offset).
    assert_eq!(code(&ol.exec(write_req(&folder, false, 5, a, None)).await, id::WRITE_PER_USER_INFORMATION), crate::rop::EC_ERROR);
    // The transfer.
    assert_eq!(code(&ol.exec(write_req(&folder, false, 0, a, Some(replica))).await, id::WRITE_PER_USER_INFORMATION), 0);
    assert_eq!(code(&ol.exec(write_req(&folder, true, a.len() as u32, b, None)).await, id::WRITE_PER_USER_INFORMATION), 0);
    // GetPerUserGuid / GetPerUserLongTermIds / GetAllPerUserLongTermIds now see the entry.
    let mut g = Writer::new();
    hdr(&mut g, id::GET_PER_USER_GUID, 0, None);
    folder.write(&mut g);
    let out = ol.exec(g.into_vec()).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_PER_USER_GUID);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.guid().unwrap(), replica);
    let mut g = Writer::new();
    hdr(&mut g, id::GET_PER_USER_GUID, 0, None);
    other.write(&mut g);
    assert_eq!(code(&ol.exec(g.into_vec()).await, id::GET_PER_USER_GUID), ec::NOT_FOUND);
    let mut g = Writer::new();
    hdr(&mut g, id::GET_PER_USER_LONG_TERM_IDS, 0, None);
    g.guid(&replica);
    let out = ol.exec(g.into_vec()).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_PER_USER_LONG_TERM_IDS);
    assert_eq!((rsp.code, rsp.r.u16().unwrap()), (0, 1));
    assert_eq!(LongTermId::read(&mut rsp.r).unwrap(), folder);
    // Another entry, then GetAll from the zero id lists both ascending and from the first one only the second.
    assert_eq!(code(&ol.exec(write_req(&other, true, 0, &data, Some(replica))).await, id::WRITE_PER_USER_INFORMATION), 0);
    let all = |start: &LongTermId| {
        let mut g = Writer::new();
        hdr(&mut g, id::GET_ALL_PER_USER_LONG_TERM_IDS, 0, None);
        start.write(&mut g);
        g.into_vec()
    };
    let out = ol.exec(all(&LongTermId { guid: Uuid::nil(), globcnt: 0 })).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_ALL_PER_USER_LONG_TERM_IDS);
    assert_eq!((rsp.code, rsp.r.u8().unwrap(), rsp.r.u16().unwrap()), (0, 1, 2));
    let mut seen = Vec::new();
    for _ in 0..2 {
        seen.push((LongTermId::read(&mut rsp.r).unwrap(), rsp.r.guid().unwrap()));
    }
    assert_eq!(seen.iter().map(|s| s.0).collect::<Vec<_>>(), vec![folder, other]);
    assert!(seen.iter().all(|s| s.1 == replica));
    assert_eq!(rsp.r.remaining(), 0);
    let out = ol.exec(all(&folder)).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_ALL_PER_USER_LONG_TERM_IDS);
    assert_eq!((rsp.code, rsp.r.u8().unwrap(), rsp.r.u16().unwrap()), (0, 1, 1));
    assert_eq!(LongTermId::read(&mut rsp.r).unwrap(), other);
    // ReadPerUserInformation: the normalized IDSET in chunks of at most MaxDataSize.
    let mut got = Vec::new();
    let mut offset = 0u32;
    loop {
        let out = ol.exec(read_req(&folder, offset, 4)).await;
        let mut rsp = Rsp::next(&mut Reader::new(&out), id::READ_PER_USER_INFORMATION);
        assert_eq!(rsp.code, 0);
        let finished = rsp.r.u8().unwrap() != 0;
        let n = usize::from(rsp.r.u16().unwrap());
        assert!(n <= 4);
        got.extend_from_slice(rsp.r.bytes(n).unwrap());
        offset += n as u32;
        if finished {
            break;
        }
    }
    assert_eq!(got, data);
    // A folder without an entry reads as an empty, finished transfer; a read at the wrong offset is ecError.
    let out = ol.exec(read_req(&LongTermId { guid: Uuid::new_v4(), globcnt: 1 }, 0, 0)).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::READ_PER_USER_INFORMATION);
    assert_eq!((rsp.code, rsp.r.u8().unwrap(), rsp.r.u16().unwrap()), (0, 1, 0));
    assert_eq!(code(&ol.exec(read_req(&folder, 7, 4)).await, id::READ_PER_USER_INFORMATION), crate::rop::EC_ERROR);
}

#[tokio::test]
async fn per_user_information_that_is_not_an_idset_is_corrupt_data() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let folder = LongTermId { guid: Uuid::new_v4(), globcnt: 9 };
    // A REPLGUID followed by a truncated GLOBSET.
    let mut bad = Uuid::new_v4().to_bytes_le().to_vec();
    bad.extend_from_slice(&[0x06, 0x01]);
    assert_eq!(code(&ol.exec(write_req(&folder, true, 0, &bad, Some(Uuid::new_v4()))).await, id::WRITE_PER_USER_INFORMATION), CORRUPT_DATA);
    let mut g = Writer::new();
    hdr(&mut g, id::GET_PER_USER_GUID, 0, None);
    folder.write(&mut g);
    assert_eq!(code(&ol.exec(g.into_vec()).await, id::GET_PER_USER_GUID), ec::NOT_FOUND);
}

#[tokio::test]
async fn transport_new_mail_raises_a_new_mail_event_with_the_given_class_and_flags() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox_row = inbox_row(&e, acct).await;
    let inbox = fid_for_folder_row(inbox_row);
    let mid = make_message(&mut ol, &e, inbox_row, "spooled").await;
    // A store-wide registration for new-mail events, then the spooler announces the message.
    let mut w = Writer::new();
    w.u8(id::REGISTER_NOTIFICATION).u8(0).u8(0).u8(1).u16(0x0002).u8(1);
    ol.exec(w.into_vec()).await;
    ol.exec(simple(id::SET_SPOOLER, 0, &[])).await;
    // The notifications ride on the response of the same Execute, after the ROP's own answer (rop, handle index, code).
    let out = ol.exec(new_mail_req(inbox, mid, b"ipm.note.custom", 0x1)).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::TRANSPORT_NEW_MAIL).code, 0);
    assert_eq!(r.u8().unwrap(), id::NOTIFY);
    r.u32().unwrap();
    r.u8().unwrap();
    assert_eq!(r.u16().unwrap(), 0x8000 | 0x0002);
    assert_eq!(StoreId::read(&mut r).unwrap(), inbox);
    assert_eq!(StoreId::read(&mut r).unwrap(), mid);
    assert_eq!(r.u32().unwrap(), 1, "the flags the spooler gave");
    assert_eq!(r.u8().unwrap(), 1, "unicode class");
    let rest: Vec<u8> = "IPM.NOTE.CUSTOM\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
    assert_eq!(r.bytes(rest.len()).unwrap(), &rest[..], "the class is upper-cased");
}
