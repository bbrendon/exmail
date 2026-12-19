//! Failed ROP responses, dual-input ROP destinations, CopyProperties, WriteStreamExtended, SetReceiveFolder and
//! AbortSubmit, through real ROP buffers.

use crate::scenario_tests::{ALICE, Ol, Rsp, account_id, create_message, get_props, hdr, open_folder, save_changes, set_props, text, val};
use crate::tests::env;
use crate::{
    ids::{StoreId, fid_for_folder_row, mid_for_item_row},
    props::{PropTag, PropValue, Style, ec, pt, read_row},
    rop::{EC_ACCESS_DENIED, EC_DST_NULL_OBJECT, EC_NULL_OBJECT},
    ropids as id,
    wire::{Reader, Writer},
};
use ex_store::FolderRole;

#[tokio::test]
async fn failed_results_carry_the_payload_exchange_serializes_after_the_code() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    // Handle index 9 holds nothing: every ROP below fails with ecNullObject. Exchange serializes the result classes below
    // with their payload whatever the code is, so the next response only parses when the tail is there.
    let mut w = Writer::new();
    // RopEmptyFolder: LogonId, handle, WantAsynchronous, WantDeleteAssociated.
    w.u8(id::EMPTY_FOLDER).u8(0).u8(9).u8(0).u8(0);
    // RopWriteStream: LogonId, handle, sized bytes.
    w.u8(id::WRITE_STREAM).u8(0).u8(9).u16(2).bytes(&[1, 2]);
    // RopWriteStreamExtended.
    w.u8(id::WRITE_STREAM_EXTENDED).u8(0).u8(9).u16(2).bytes(&[1, 2]);
    // RopReadStream: LogonId, handle, byte count.
    w.u8(id::READ_STREAM).u8(0).u8(9).u16(10);
    // RopGetStoreState: implemented; the last response proves the walk stayed in step.
    w.u8(id::GET_STORE_STATE).u8(0).u8(0);
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::EMPTY_FOLDER);
    assert_eq!(rsp.code, EC_NULL_OBJECT);
    r = rsp.r;
    assert_eq!(r.u8().unwrap(), 0, "EmptyFolder: PartialCompletion");
    let rsp = Rsp::next(&mut r, id::WRITE_STREAM);
    assert_eq!(rsp.code, EC_NULL_OBJECT);
    r = rsp.r;
    assert_eq!(r.u16().unwrap(), 0, "WriteStream: written size");
    let rsp = Rsp::next(&mut r, id::WRITE_STREAM_EXTENDED);
    assert_eq!(rsp.code, EC_NULL_OBJECT);
    r = rsp.r;
    assert_eq!(r.u32().unwrap(), 0, "WriteStreamExtended: written size");
    let rsp = Rsp::next(&mut r, id::READ_STREAM);
    assert_eq!(rsp.code, EC_NULL_OBJECT);
    r = rsp.r;
    assert_eq!(r.u16().unwrap(), 0, "ReadStream: data size");
    let rsp = Rsp::next(&mut r, id::GET_STORE_STATE);
    assert_eq!(rsp.code, 0);
}

#[tokio::test]
async fn copy_to_stream_and_fast_transfer_failures_carry_their_counts() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let mut w = Writer::new();
    // RopCopyToStream: LogonId, source, destination, byte count.
    w.u8(id::COPY_TO_STREAM).u8(0).u8(9).u8(8).u64(10);
    // RopFastTransferSourceGetBuffer: LogonId, handle, buffer size.
    w.u8(id::FAST_TRANSFER_SOURCE_GET_BUFFER).u8(0).u8(9).u16(100);
    // RopFastTransferDestinationPutBuffer: LogonId, handle, sized data.
    w.u8(id::FAST_TRANSFER_DESTINATION_PUT_BUFFER).u8(0).u8(9).u16(1).bytes(&[0]);
    w.u8(id::GET_STORE_STATE).u8(0).u8(0);
    let out = ol.exec(w.into_vec()).await;
    let mut r = Reader::new(&out);
    // BytesRead and BytesWritten follow the code.
    let rsp = Rsp::next(&mut r, id::COPY_TO_STREAM);
    assert_eq!(rsp.code, EC_NULL_OBJECT);
    r = rsp.r;
    r.skip(16).unwrap();
    let rsp = Rsp::next(&mut r, id::FAST_TRANSFER_SOURCE_GET_BUFFER);
    assert_eq!(rsp.code, EC_NULL_OBJECT);
    r = rsp.r;
    // TransferStatus Error, progress, steps, move-user, data size.
    assert_eq!((r.u16().unwrap(), r.u16().unwrap(), r.u16().unwrap(), r.u8().unwrap(), r.u16().unwrap()), (0, 0, 0, 0, 0));
    let rsp = Rsp::next(&mut r, id::FAST_TRANSFER_DESTINATION_PUT_BUFFER);
    assert_eq!(rsp.code, EC_NULL_OBJECT);
    r = rsp.r;
    r.skip(2 + 2 + 2 + 1 + 2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::GET_STORE_STATE).code, 0);
}

#[tokio::test]
async fn a_missing_destination_is_ec_dst_null_object_with_the_destination_index() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox = ol.fids[4];
    let mut req = open_folder(0, 1, inbox);
    // RopCopyProperties: LogonId, source, destination, WantAsynchronous, CopyFlags, tag count.
    let mut w = Writer::new();
    w.u8(id::COPY_PROPERTIES).u8(0).u8(1).u8(9).u8(0).u8(0).u16(0);
    req.extend(w.into_vec());
    // RopCopyTo: LogonId, source, destination, WantAsynchronous, WantSubObjects, CopyFlags, tag count.
    let mut w = Writer::new();
    w.u8(id::COPY_TO).u8(0).u8(1).u8(9).u8(0).u8(0).u8(0).u16(0);
    req.extend(w.into_vec());
    // RopMoveCopyMessages: LogonId, source, destination, count, ids, WantAsynchronous, WantCopy.
    let mut w = Writer::new();
    w.u8(id::MOVE_COPY_MESSAGES).u8(0).u8(1).u8(9).u16(0).u8(0).u8(1);
    req.extend(w.into_vec());
    // RopMoveFolder: LogonId, source, destination, WantAsynchronous, UseUnicode, FolderId, name.
    let mut w = Writer::new();
    w.u8(id::MOVE_FOLDER).u8(0).u8(1).u8(9).u8(0).u8(1);
    inbox.write(&mut w);
    w.utf16z("x");
    req.extend(w.into_vec());
    let mut w = Writer::new();
    w.u8(id::GET_STORE_STATE).u8(0).u8(0);
    req.extend(w.into_vec());
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_FOLDER).code, 0);
    r.skip(2).unwrap();
    for (rop, partial) in [(id::COPY_PROPERTIES, false), (id::COPY_TO, false), (id::MOVE_COPY_MESSAGES, true), (id::MOVE_FOLDER, true)] {
        let rsp = Rsp::next(&mut r, rop);
        assert_eq!(rsp.code, EC_DST_NULL_OBJECT, "rop {rop:#04x}");
        r = rsp.r;
        assert_eq!(r.u32().unwrap(), 9, "the destination handle index");
        if partial {
            assert_eq!(r.u8().unwrap(), 0, "PartialCompletion");
        }
    }
    assert_eq!(Rsp::next(&mut r, id::GET_STORE_STATE).code, 0);
}

#[tokio::test]
async fn copy_properties_copies_the_listed_properties_and_honours_no_replace() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = fid_for_folder_row(e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id);
    let subject = PropTag::new(0x0037, pt::UNICODE);
    let class = PropTag::new(0x001A, pt::UNICODE);
    let mut req = open_folder(0, 1, drafts);
    req.extend(create_message(1, 2, drafts));
    req.extend(set_props(2, &[(class, PropValue::Unicode("IPM.Note".into())), (subject, PropValue::Unicode("From the source".into()))]));
    req.extend(create_message(1, 3, drafts));
    req.extend(set_props(3, &[(class, PropValue::Unicode("IPM.Note".into())), (subject, PropValue::Unicode("Keep me".into()))]));
    ol.exec(req).await;
    let copy = |flags: u8, src: u8, dst: u8| {
        let mut w = Writer::new();
        w.u8(id::COPY_PROPERTIES).u8(0).u8(src).u8(dst).u8(0).u8(flags).u16(1).u32(subject.0);
        w.into_vec()
    };
    let read = |out: Vec<u8>| {
        let mut r = Reader::new(&out);
        let rsp = Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC);
        assert_eq!(rsp.code, 0);
        let mut b = rsp.r;
        text(&read_row(&mut b, &[subject], Style::Rop).unwrap()[0])
    };
    // NoReplace keeps what the destination has.
    let out = ol.exec(copy(2, 2, 3)).await;
    let mut r = Reader::new(&out);
    let rsp = Rsp::next(&mut r, id::COPY_PROPERTIES);
    assert_eq!(rsp.code, 0);
    let mut b = rsp.r;
    assert_eq!(b.u16().unwrap(), 0, "no property problems");
    assert_eq!(read(ol.exec(get_props(3, &[subject])).await), "Keep me");
    // Without it the value is replaced.
    assert_eq!(Rsp::next(&mut Reader::new(&ol.exec(copy(0, 2, 3)).await), id::COPY_PROPERTIES).code, 0);
    assert_eq!(read(ol.exec(get_props(3, &[subject])).await), "From the source");
    // Unknown flag bits are ecNotSupported; a message onto itself is ecAccessDenied.
    assert_eq!(Rsp::next(&mut Reader::new(&ol.exec(copy(4, 2, 3)).await), id::COPY_PROPERTIES).code, ec::NOT_SUPPORTED);
    assert_eq!(Rsp::next(&mut Reader::new(&ol.exec(copy(0, 2, 2)).await), id::COPY_PROPERTIES).code, EC_ACCESS_DENIED);
    // A message cannot receive the properties of a folder.
    assert_eq!(Rsp::next(&mut Reader::new(&ol.exec(copy(0, 1, 3)).await), id::COPY_PROPERTIES).code, ec::NOT_SUPPORTED);
}

#[tokio::test]
async fn write_stream_extended_counts_in_32_bits() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = fid_for_folder_row(e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id);
    let mut req = open_folder(0, 1, drafts);
    req.extend(create_message(1, 2, drafts));
    // RopOpenStream on PidTagBody (Unicode) in Create mode.
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_STREAM, 2, Some(3));
    w.u32(PropTag::new(0x1000, pt::UNICODE).0).u8(2);
    req.extend(w.into_vec());
    let mut w = Writer::new();
    hdr(&mut w, id::WRITE_STREAM_EXTENDED, 3, None);
    w.u16(4).bytes(&[b'h', 0, b'i', 0]);
    req.extend(w.into_vec());
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_FOLDER).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::CREATE_MESSAGE).code, 0);
    r.skip(1).unwrap();
    let rsp = Rsp::next(&mut r, id::OPEN_STREAM);
    assert_eq!(rsp.code, 0);
    r = rsp.r;
    r.skip(4).unwrap();
    let mut rsp = Rsp::next(&mut r, id::WRITE_STREAM_EXTENDED);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.u32().unwrap(), 4);
}

#[tokio::test]
async fn set_receive_folder_validates_like_the_store_before_writing() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let set = |class: &[u8], fid: u64| {
        let mut w = Writer::new();
        w.u8(id::SET_RECEIVE_FOLDER).u8(0).u8(0).u64(fid);
        w.bytes(class).u8(0);
        w.into_vec()
    };
    let inbox = ol.fids[4].raw() as u64;
    let code = |out: Vec<u8>| Rsp::next(&mut Reader::new(&out), id::SET_RECEIVE_FOLDER).code;
    assert_eq!(code(ol.exec(set(b"IPM.Foo..Bar", inbox)).await), ec::INVALID_PARAMETER);
    assert_eq!(code(ol.exec(set(b"ipm", inbox)).await), EC_ACCESS_DENIED);
    assert_eq!(code(ol.exec(set(b"Report.IPM", inbox)).await), EC_ACCESS_DENIED);
    assert_eq!(code(ol.exec(set(b"", 0)).await), crate::rop::EC_ERROR);
}

#[tokio::test]
async fn abort_submit_of_a_message_that_is_not_queued_is_not_in_queue() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts_row = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let drafts = fid_for_folder_row(drafts_row);
    let mut req = open_folder(0, 1, drafts);
    req.extend(create_message(1, 2, drafts));
    req.extend(set_props(2, &[(PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode("IPM.Note".into())), (PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode("Draft".into()))]));
    req.extend(save_changes(3, 2));
    ol.exec(req).await;
    let items = e.state.store.items(alice, drafts_row).await.unwrap();
    let mid = mid_for_item_row(items[0].id);
    let abort = |fid: StoreId, mid: StoreId| {
        let mut w = Writer::new();
        w.u8(id::ABORT_SUBMIT).u8(0).u8(0);
        fid.write(&mut w);
        mid.write(&mut w);
        w.into_vec()
    };
    let code = |out: Vec<u8>| Rsp::next(&mut Reader::new(&out), id::ABORT_SUBMIT).code;
    assert_eq!(code(ol.exec(abort(drafts, mid)).await), 0x8004_0601);
    assert_eq!(code(ol.exec(abort(drafts, mid_for_item_row(999_999))).await), ec::NOT_FOUND);
}

#[tokio::test]
async fn get_properties_specific_without_tags_is_invalid_param() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox = ol.fids[4];
    let mut req = open_folder(0, 1, inbox);
    req.extend(get_props(1, &[]));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_FOLDER).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::GET_PROPERTIES_SPECIFIC).code, ec::INVALID_PARAMETER);
}

#[tokio::test]
async fn receive_folder_table_persists_and_matches_the_longest_class() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let inbox = ol.fids[4];
    let root = e.state.store.folder_by_role(alice, FolderRole::MsgFolderRoot).await.unwrap().id;
    let appts = e.state.store.create_folder(alice, root, "Appts", "IPF.Appointment").await.unwrap().id;
    let appts_fid = fid_for_folder_row(appts);
    let set = |class: &[u8], fid: u64| {
        let mut w = Writer::new();
        w.u8(id::SET_RECEIVE_FOLDER).u8(0).u8(0).u64(fid);
        w.bytes(class).u8(0);
        w.into_vec()
    };
    let get = |class: &[u8]| {
        let mut w = Writer::new();
        w.u8(id::GET_RECEIVE_FOLDER).u8(0).u8(0);
        w.bytes(class).u8(0);
        w.into_vec()
    };
    let code = |out: &[u8], rop: u8| Rsp::next(&mut Reader::new(out), rop).code;
    // Defaults: everything but IPC goes to the Inbox, the stored class comes back upper-case.
    let out = ol.exec(get(b"report.ipm.note")).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_RECEIVE_FOLDER);
    assert_eq!(rsp.code, 0);
    assert_eq!(StoreId::read(&mut rsp.r).unwrap(), inbox);
    assert_eq!(rsp.r.cstr().unwrap(), b"REPORT.IPM");
    // Persist a class, then the longest prefix wins.
    assert_eq!(code(&ol.exec(set(b"IPM.Appointment", appts_fid.raw())).await, id::SET_RECEIVE_FOLDER), 0);
    let out = ol.exec(get(b"IPM.Appointment.Recurring")).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_RECEIVE_FOLDER);
    assert_eq!(rsp.code, 0);
    assert_eq!(StoreId::read(&mut rsp.r).unwrap(), appts_fid);
    assert_eq!(rsp.r.cstr().unwrap(), b"IPM.APPOINTMENT");
    let out = ol.exec(get(b"IPM.Note")).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_RECEIVE_FOLDER);
    assert_eq!(StoreId::read(&mut rsp.r).unwrap(), inbox);
    assert_eq!(rsp.r.cstr().unwrap(), b"IPM");
    // The table lists the five rows in class order.
    let mut w = Writer::new();
    w.u8(id::GET_RECEIVE_FOLDER_TABLE).u8(0).u8(0);
    let out = ol.exec(w.into_vec()).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_RECEIVE_FOLDER_TABLE);
    assert_eq!(rsp.code, 0);
    assert_eq!(rsp.r.u32().unwrap(), 5);
    let cols = [PropTag::new(0x6748, pt::I8), PropTag::new(0x001A, pt::STRING8), PropTag::new(0x3008, pt::SYSTIME)];
    let mut classes = Vec::new();
    for _ in 0..5 {
        let cells = read_row(&mut rsp.r, &cols, Style::Rop).unwrap();
        classes.push(match val(&cells[1]) { PropValue::Str8(b) => String::from_utf8(b.clone()).unwrap(), v => panic!("{v:?}") });
    }
    assert_eq!(classes, ["", "IPC", "IPM", "IPM.APPOINTMENT", "REPORT.IPM"]);
    // A folder that does not exist is ecNotFound; a receive folder cannot be deleted; a zero folder removes the class.
    assert_eq!(code(&ol.exec(set(b"IPM.Task", fid_for_folder_row(987_654).raw())).await, id::SET_RECEIVE_FOLDER), ec::NOT_FOUND);
    assert!(e.state.store.is_receive_folder(alice, appts).await.unwrap());
    assert_eq!(code(&ol.exec(set(b"IPM.Appointment", 0)).await, id::SET_RECEIVE_FOLDER), 0);
    assert!(!e.state.store.is_receive_folder(alice, appts).await.unwrap());
    let out = ol.exec(get(b"IPM.Appointment")).await;
    let mut rsp = Rsp::next(&mut Reader::new(&out), id::GET_RECEIVE_FOLDER);
    assert_eq!(StoreId::read(&mut rsp.r).unwrap(), inbox);
}

#[tokio::test]
async fn set_message_flags_changes_only_unsent() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts_row = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let drafts = fid_for_folder_row(drafts_row);
    let mut req = open_folder(0, 1, drafts);
    req.extend(create_message(1, 2, drafts));
    req.extend(set_props(2, &[(PropTag::new(0x001A, pt::UNICODE), PropValue::Unicode("IPM.Note".into())), (PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode("Draft".into()))]));
    req.extend(save_changes(3, 2));
    ol.exec(req).await;
    let item = e.state.store.items(alice, drafts_row).await.unwrap()[0].id;
    let mid = mid_for_item_row(item);
    let unsent = || async { e.state.store.item(alice, item).await.unwrap().flags.contains(ex_store::Flags::DRAFT) };
    assert!(unsent().await, "a saved new message is unsent");
    let run = |mid: StoreId, flags: u32, mask: u32| {
        let mut w = Writer::new();
        w.bytes(&open_folder(0, 1, drafts));
        w.u8(id::SET_MESSAGE_FLAGS).u8(0).u8(1);
        mid.write(&mut w);
        w.u32(flags).u32(mask);
        w.into_vec()
    };
    let code = |out: Vec<u8>| {
        let mut r = Reader::new(&out);
        r = Rsp::next(&mut r, id::OPEN_FOLDER).r;
        r.skip(2).unwrap();
        Rsp::next(&mut r, id::SET_MESSAGE_FLAGS).code
    };
    // Only 0x08 may be in the mask.
    assert_eq!(code(ol.exec(run(mid, 0, 0x01)).await), ec::INVALID_PARAMETER);
    assert!(unsent().await);
    assert_eq!(code(ol.exec(run(mid, 0, 0x08)).await), 0);
    assert!(!unsent().await);
    assert_eq!(code(ol.exec(run(mid, 0x08, 0x08)).await), 0);
    assert!(unsent().await);
    // An empty mask clears Unsent (`unsent = (mask & flags) != 0`).
    assert_eq!(code(ol.exec(run(mid, 0x08, 0)).await), 0);
    assert!(!unsent().await);
    assert_eq!(code(ol.exec(run(mid_for_item_row(999_999), 0, 0x08)).await), ec::NOT_FOUND);
}

#[tokio::test]
async fn lock_and_unlock_region_stream_are_not_implemented() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let drafts = fid_for_folder_row(e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id);
    let mut req = open_folder(0, 1, drafts);
    req.extend(create_message(1, 2, drafts));
    let mut w = Writer::new();
    hdr(&mut w, id::OPEN_STREAM, 2, Some(3));
    w.u32(PropTag::new(0x1000, pt::UNICODE).0).u8(2);
    req.extend(w.into_vec());
    for rop in [id::LOCK_REGION_STREAM, id::UNLOCK_REGION_STREAM] {
        let mut w = Writer::new();
        hdr(&mut w, rop, 3, None);
        w.u64(0).u64(10).u32(1);
        req.extend(w.into_vec());
    }
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_FOLDER).code, 0);
    r.skip(2).unwrap();
    assert_eq!(Rsp::next(&mut r, id::CREATE_MESSAGE).code, 0);
    r.skip(1).unwrap();
    let rsp = Rsp::next(&mut r, id::OPEN_STREAM);
    assert_eq!(rsp.code, 0);
    r = rsp.r;
    r.skip(4).unwrap();
    assert_eq!(Rsp::next(&mut r, id::LOCK_REGION_STREAM).code, ec::NOT_IMPLEMENTED);
    assert_eq!(Rsp::next(&mut r, id::UNLOCK_REGION_STREAM).code, ec::NOT_IMPLEMENTED);
}

/// One WriteStreamExtended request.
fn write_extended(idx: u8, data: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::WRITE_STREAM_EXTENDED, idx, None);
    w.u16(data.len() as u16).bytes(data);
    w.into_vec()
}

/// Outlook in Cached Mode writes an attachment of more than about 32 KB in one Execute of several chained buffers: the
/// first has OpenStream, WriteStreamExtended with 1024 bytes and the handle table, each later one has only another
/// WriteStreamExtended that continues the first.
#[tokio::test]
async fn a_large_attachment_written_in_chained_buffers_is_stored_whole() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let drafts = fid_for_folder_row(e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id);
    // The size of the file that arrived empty, and one whose chained bytes are no multiple of four.
    for size in [51_906usize, 100_001] {
        let data: Vec<u8> = (0..size as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let mut ol = Ol::start(&e, ALICE).await;
        let mut req = create_message(0, 1, drafts);
        req.extend(set_props(1, &[(PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode(format!("chained {size}")))]));
        hdr_into(&mut req, id::CREATE_ATTACHMENT, 1, 2);
        req.extend(set_props(2, &[(PropTag::new(0x3705, pt::LONG), PropValue::I32(1)), (PropTag::new(0x3707, pt::UNICODE), PropValue::Unicode("a.bin".into()))]));
        ol.exec(req).await;

        let mut first = Writer::new();
        hdr(&mut first, id::OPEN_STREAM, 2, Some(3));
        first.u32(0x3701_0102).u8(2);
        let mut first = first.into_vec();
        first.extend(write_extended(3, &data[..1024]));
        let later = data[1024..].chunks(32_000).map(|c| write_extended(3, c)).collect();
        let (error, out) = ol.exec_chained(first, later).await;
        assert_eq!(error, 0);
        let mut r = Reader::new(&out);
        let rsp = Rsp::next(&mut r, id::OPEN_STREAM);
        assert_eq!(rsp.code, 0);
        r = rsp.r;
        assert_eq!(r.u32().unwrap(), 0, "a created stream is empty");
        let rsp = Rsp::next(&mut r, id::WRITE_STREAM_EXTENDED);
        assert_eq!(rsp.code, 0);
        r = rsp.r;
        assert_eq!(r.u32().unwrap() as usize, size, "one result with the bytes of every buffer");
        assert!(r.is_empty());

        let mut req = vec![id::RELEASE, 0, 3, id::SAVE_CHANGES_ATTACHMENT, 0, 4, 2, 0x0A];
        req.extend(save_changes(1, 1));
        ol.exec(req).await;
        let item = e.state.store.items(alice, e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id).await.unwrap().into_iter().find(|i| i.subject == format!("chained {size}")).unwrap();
        let raw = e.state.store.item_content(&item).await.unwrap();
        let doc = crate::mimeview::MimeDoc::parse(&raw);
        assert_eq!(doc.attachments.len(), 1);
        assert!(doc.attachments[0].data == data, "{size}: the file is stored as it was written, got {} bytes", doc.attachments[0].data.len());
    }
}

fn hdr_into(v: &mut Vec<u8>, rop: u8, in_idx: u8, out_idx: u8) {
    let mut w = Writer::new();
    hdr(&mut w, rop, in_idx, Some(out_idx));
    v.extend(w.into_vec());
}

#[tokio::test]
async fn chained_buffers_that_do_not_continue_the_last_rop_are_refused() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    let write = |idx| write_extended(idx, b"abcd");
    let state = || vec![id::GET_STORE_STATE, 0, 0];
    for (what, first, later) in [
        ("another ROP", write(9), state()),
        ("another handle", write(9), write(8)),
        ("two ROPs", write(9), [write(9), write(9)].concat()),
        ("no ROP", write(9), Vec::new()),
        ("not a ROP that chains", state(), state()),
        ("nothing to continue", Vec::new(), write(9)),
    ] {
        let (error, _) = ol.exec_chained(first, vec![later]).await;
        assert_eq!(error, ec::RPC_FORMAT, "{what}");
    }
}

/// PidTagHtml is in the code page the client names in PidTagInternetCodepage (the
/// item's MIME charset is its InternetCpid, `ConvertUtils.GetItemMimeCharset`).
#[tokio::test]
async fn an_html_body_is_read_in_the_code_page_the_client_names() {
    let e = env().await;
    let alice = account_id(&e, ALICE).await;
    let folder = e.state.store.folder_by_role(alice, FolderRole::Drafts).await.unwrap().id;
    let drafts = fid_for_folder_row(folder);
    for (subject, cpid, bytes, want) in [
        ("western", Some(1252), b"<html><body>It\x92s \xe9t\xe9</body></html>".to_vec(), "It\u{2019}s \u{e9}t\u{e9}"),
        ("latin1", Some(28591), b"<html><body>\xe9t\xe9</body></html>".to_vec(), "\u{e9}t\u{e9}"),
        ("cyrillic", Some(1251), b"<html><body>\xcf\xf0\xe8\xe2\xe5\xf2</body></html>".to_vec(), "\u{41f}\u{440}\u{438}\u{432}\u{435}\u{442}"),
        ("utf8", Some(65001), "<html><body>It\u{2019}s</body></html>".as_bytes().to_vec(), "It\u{2019}s"),
        // A body downloaded as UTF-8 before the code page came with it goes back with the code page Outlook guessed.
        ("guessed", Some(28591), "<html><body>2:27\u{202f}PM</body></html>".as_bytes().to_vec(), "2:27\u{202f}PM"),
        ("unnamed", None, "<html><body>It\u{2019}s</body></html>".as_bytes().to_vec(), "It\u{2019}s"),
        ("unnamed western", None, b"<html><body>It\x92s</body></html>".to_vec(), "It\u{2019}s"),
    ] {
        let mut ol = Ol::start(&e, ALICE).await;
        let mut props = vec![(PropTag::new(0x0037, pt::UNICODE), PropValue::Unicode(subject.into())), (PropTag::new(0x1013, pt::BINARY), PropValue::Binary(bytes))];
        props.extend(cpid.map(|c| (PropTag::new(0x3FDE, pt::LONG), PropValue::I32(c))));
        let mut req = create_message(0, 1, drafts);
        req.extend(set_props(1, &props));
        req.extend(save_changes(1, 1));
        ol.exec(req).await;
        let item = e.state.store.items(alice, folder).await.unwrap().into_iter().find(|i| i.subject == subject).unwrap();
        let doc = crate::mimeview::MimeDoc::parse(&e.state.store.item_content(&item).await.unwrap());
        assert!(doc.html.as_deref().unwrap().contains(want), "{subject}: {:?}", doc.html);
    }
}
