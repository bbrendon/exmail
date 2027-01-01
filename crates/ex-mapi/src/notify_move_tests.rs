//! Moves, copies and new mail as Exchange tells them to a MAPI client, read off real Execute responses.
//!

use crate::ids::{StoreId, fid_for_folder_row, mid_for_item_row};
use crate::props::{PropTag, pt};
use crate::ropids as id;
use crate::scenario_tests::{ALICE, Ol, Rsp, account_id, hierarchy_table, mail, mid_list, open_folder, open_message, query_rows, set_columns};
use crate::tests::{Env, env};
use crate::wire::{Reader, Writer};
use ex_store::{Flags, FolderRole};

const NEW_MAIL: u16 = 0x0002;
const CREATED: u16 = 0x0004;
const DELETED: u16 = 0x0008;
const MODIFIED: u16 = 0x0010;
const MOVED: u16 = 0x0020;
const COPIED: u16 = 0x0040;
const TABLE: u16 = 0x0100;
const ALL_OBJECT: u16 = NEW_MAIL | CREATED | DELETED | MODIFIED | MOVED | COPIED;
const MESSAGE: u16 = 0x8000;
const ROW_ADDED: u16 = 3;
const ROW_MODIFIED: u16 = 5;
const ROW_DELETED: u16 = 4;

/// One RopNotify: the registration or table it names, the notification flags, the table event and the ids in wire order
/// (of a table event: the row's folder and message).
#[derive(Debug, Clone, PartialEq)]
struct Note {
    /// Of a table event with a row: its property row.
    row: Vec<u8>,
    handle: u32,
    flags: u16,
    event: u16,
    ids: Vec<StoreId>,
}

fn parse(out: &[u8]) -> Vec<Note> {
    let mut r = Reader::new(out);
    let mut v = Vec::new();
    while !r.is_empty() {
        assert_eq!(r.u8().unwrap(), id::NOTIFY, "a RopNotify: {out:02x?}");
        let handle = r.u32().unwrap();
        r.u8().unwrap();
        let flags = r.u16().unwrap();
        let message = flags & MESSAGE != 0;
        let mut ids = Vec::new();
        let mut event = 0;
        let mut row = Vec::new();
        let take = |r: &mut Reader<'_>, ids: &mut Vec<StoreId>, n: usize| (0..n).for_each(|_| ids.push(StoreId::read(r).unwrap()));
        match flags & 0x0FFF {
            TABLE => {
                event = r.u16().unwrap();
                if event != 1 {
                    take(&mut r, &mut ids, 2);
                    r.skip(4).unwrap();
                    if event != ROW_DELETED {
                        r.skip(8 + 8 + 4).unwrap();
                        let n = r.u16().unwrap() as usize;
                        row = (0..n).map(|_| r.u8().unwrap()).collect();
                    }
                }
            }
            NEW_MAIL => {
                take(&mut r, &mut ids, 2);
                r.skip(4).unwrap();
                assert_eq!(r.u8().unwrap(), 1, "unicode class");
                assert_eq!(r.utf16z().unwrap(), "IPM.NOTE");
            }
            CREATED | MODIFIED => {
                take(&mut r, &mut ids, if message || flags & 0x0FFF == CREATED { 2 } else { 1 });
                assert_eq!(r.u16().unwrap(), 0, "no tags");
                r.skip(if flags & 0x1000 != 0 { 4 } else { 0 }).unwrap();
                r.skip(if flags & 0x2000 != 0 { 4 } else { 0 }).unwrap();
            }
            DELETED => take(&mut r, &mut ids, 2),
            // A message: FID, MID, OldFID, OldMID. A folder: FID, ParentFID, OldFID, OldParentFID.
            MOVED | COPIED => take(&mut r, &mut ids, 4),
            other => panic!("unknown notification {other:#06x}"),
        }
        v.push(Note { row, handle, flags, event, ids });
    }
    v
}

/// RopRegisterNotification into the handle slot `slot`; `on`: a folder or message, else the whole store.
async fn register(ol: &mut Ol<'_>, slot: u8, types: u16, on: Option<(StoreId, StoreId)>) -> u32 {
    let mut w = Writer::new();
    w.u8(id::REGISTER_NOTIFICATION).u8(0).u8(0).u8(slot).u16(types);
    match on {
        Some((fid, mid)) => {
            w.u8(0);
            fid.write(&mut w);
            mid.write(&mut w);
        }
        None => {
            w.u8(1);
        }
    }
    ol.exec(w.into_vec()).await;
    ol.hs[slot as usize]
}

/// The notifications of everything that happened up to now.
async fn pending(ol: &mut Ol<'_>) -> Vec<Note> {
    // Let the session's pump see the store events.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    parse(&ol.exec(vec![]).await)
}

/// Runs one ROP whose response is `RopId, index, result, PartialCompletion` and returns the notifications that rode on
/// it or follow it.
async fn run(ol: &mut Ol<'_>, rop: Vec<u8>) -> Vec<Note> {
    let out = ol.exec(rop).await;
    assert_eq!(out[2..6], [0, 0, 0, 0], "the ROP succeeded: {out:02x?}");
    let mut notes = parse(&out[7..]);
    notes.extend(pending(ol).await);
    notes
}

/// The object notifications of a registration, without the folder counts.
fn of(notes: &[Note], handle: u32) -> Vec<(u16, Vec<StoreId>)> {
    notes.iter().filter(|n| n.handle == handle && n.flags & 0x3000 == 0).map(|n| (n.flags, n.ids.clone())).collect()
}

async fn folder(e: &Env, acct: i64, parent: i64, name: &str) -> i64 {
    e.state.store.create_folder(acct, parent, name, "IPF.Note").await.unwrap().id
}

async fn role(e: &Env, acct: i64, role: FolderRole) -> i64 {
    e.state.store.folder_by_role(acct, role).await.unwrap().id
}

async fn append(e: &Env, acct: i64, folder: i64, flags: Flags) -> i64 {
    let raw = mail("Dave <dave@example.test>", ALICE, "Fresh", "hello");
    e.state.store.append_message(acct, folder, &raw, flags, &[], None).await.unwrap().id
}

/// Opens the folder into `slot` and its hierarchy table into `slot + 1`, reads the rows; returns the table's handle.
async fn table_of(ol: &mut Ol<'_>, slot: u8, folder: i64) -> u32 {
    let mut req = open_folder(0, slot, fid_for_folder_row(folder));
    req.extend(hierarchy_table(slot, slot + 1, 0));
    req.extend(set_columns(slot + 1, &[PropTag::new(0x6748, pt::I8), PropTag::new(0x3001, pt::UNICODE)]));
    req.extend(query_rows(slot + 1, true, 100));
    let out = ol.exec(req).await;
    let mut r = Reader::new(&out);
    assert_eq!(Rsp::next(&mut r, id::OPEN_FOLDER).code, 0);
    ol.hs[usize::from(slot) + 1]
}

#[tokio::test]
async fn a_moved_folder_leaves_the_old_parents_table_and_is_told_as_moved() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = role(&e, acct, FolderRole::Inbox).await;
    let a = folder(&e, acct, inbox, "A").await;
    let b = folder(&e, acct, inbox, "B").await;
    let c = folder(&e, acct, a, "C").await;
    let mut ol = Ol::start(&e, ALICE).await;
    let store_reg = register(&mut ol, 1, ALL_OBJECT, None).await;
    let old_reg = register(&mut ol, 2, ALL_OBJECT, Some((fid_for_folder_row(a), StoreId::new(0, 0)))).await;
    let old_table = table_of(&mut ol, 3, a).await;
    let new_table = table_of(&mut ol, 5, b).await;
    pending(&mut ol).await;

    e.state.store.update_folder(acct, c, None, Some(b)).await.unwrap();
    let notes = pending(&mut ol).await;
    let (fc, fa, fb) = (fid_for_folder_row(c), fid_for_folder_row(a), fid_for_folder_row(b));
    let moved = vec![(MOVED, vec![fc, fb, fc, fa])];
    // The move, then the parents whose number of subfolders it changed: the new one, the old one.
    let all = [moved.clone(), vec![(MODIFIED, vec![fb]), (MODIFIED, vec![fa])]].concat();
    assert_eq!(of(&notes, store_reg), all, "{notes:?}");
    let old = [moved, vec![(MODIFIED, vec![fa])]].concat();
    assert_eq!(of(&notes, old_reg), old, "the old parent's watcher (FolderSubscription: OldParentFid): {notes:?}");
    let rows = |h: u32| notes.iter().filter(|n| n.handle == h).map(|n| (n.event, n.ids[0])).collect::<Vec<_>>();
    // (`A` and `B` are each other's siblings, not rows of their own tables.)
    assert_eq!(rows(old_table), vec![(ROW_DELETED, fc)], "{notes:?}");
    assert_eq!(rows(new_table), vec![(ROW_ADDED, fc)], "{notes:?}");
}

#[tokio::test]
async fn only_a_delivery_is_new_mail() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = role(&e, acct, FolderRole::Inbox).await;
    let drafts = role(&e, acct, FolderRole::Drafts).await;
    let a = append(&e, acct, drafts, Flags::default()).await;
    let b = append(&e, acct, drafts, Flags::default()).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let reg = register(&mut ol, 1, ALL_OBJECT, None).await;
    let (fi, fd) = (fid_for_folder_row(inbox), fid_for_folder_row(drafts));

    e.state.store.move_item(acct, a, inbox).await.unwrap();
    let ma = mid_for_item_row(a);
    let notes = pending(&mut ol).await;
    assert_eq!(of(&notes, reg), vec![(MESSAGE | MOVED, vec![fi, ma, fd, ma])], "{notes:?}");

    // RopMoveCopyMessages with WantCopy: the message is copied, not created and not new mail.
    let mut req = open_folder(0, 2, fd);
    req.extend(open_folder(0, 3, fi));
    let mut cp = Writer::new();
    cp.u8(id::MOVE_COPY_MESSAGES).u8(0).u8(2).u8(3);
    cp.bytes(&mid_list(&[mid_for_item_row(b)]));
    cp.u8(0).u8(1);
    let cp = cp.into_vec();
    let cp_len = cp.len();
    req.extend(cp);
    ol.exec(req.drain(..req.len() - cp_len).collect()).await;
    let notes = run(&mut ol, req).await;
    let copy = e.state.store.changes(acct, inbox, 0).await.unwrap().changed.iter().map(|i| i.id).find(|i| *i != a).unwrap();
    assert_eq!(of(&notes, reg), vec![(MESSAGE | COPIED, vec![fi, mid_for_item_row(copy), fd, mid_for_item_row(b)])], "{notes:?}");

    let new = e.state.store.append_delivered(acct, inbox, &mail("d@example.test", ALICE, "Real", "x"), Flags::default()).await.unwrap().id;
    let notes = pending(&mut ol).await;
    let mn = mid_for_item_row(new);
    assert_eq!(of(&notes, reg), vec![(MESSAGE | CREATED, vec![fi, mn]), (MESSAGE | NEW_MAIL, vec![fi, mn])], "{notes:?}");
}

#[tokio::test]
async fn clearing_pending_receipts_is_told_as_a_modification_only() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = role(&e, acct, FolderRole::Inbox).await;
    let a = append(&e, acct, inbox, Flags::READ_RECEIPT_PENDING).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let reg = register(&mut ol, 1, ALL_OBJECT, None).await;
    let fi = fid_for_folder_row(inbox);
    let ma = mid_for_item_row(a);
    let mut req = open_folder(0, 3, fi);
    let mut w = Writer::new();
    w.u8(id::GET_CONTENTS_TABLE).u8(0).u8(3).u8(4).u8(0);
    req.extend(w.into_vec());
    req.extend(set_columns(4, &[PropTag::new(0x674A, pt::I8)]));
    req.extend(query_rows(4, true, 100));
    req.extend(open_message(0, 5, fi, ma));
    ol.exec(req).await;
    let table = ol.hs[4];
    pending(&mut ol).await;
    let before = e.state.store.modseq(acct).await.unwrap();

    let mut w = Writer::new();
    w.u8(id::SET_MESSAGE_READ_FLAG).u8(0).u8(5).u8(5).u8(0x60);
    let out = ol.exec(w.into_vec()).await;
    assert_eq!(out[2..7], [0, 0, 0, 0, 0], "{out:02x?}");
    let mut notes = parse(&out[7..]);
    notes.extend(pending(&mut ol).await);
    assert_eq!(e.state.store.modseq(acct).await.unwrap(), before);
    assert_eq!(of(&notes, reg), vec![(MESSAGE | MODIFIED, vec![fi, ma])], "{notes:?}");
    assert_eq!(notes.iter().filter(|n| n.handle == table).map(|n| (n.event, n.ids[1])).collect::<Vec<_>>(), vec![(ROW_MODIFIED, ma)], "{notes:?}");
    assert_eq!(notes.len(), 2, "no folder counts: {notes:?}");
}

/// Events keep their order: a change and then a move are Modified, then Moved.
#[tokio::test]
async fn a_change_then_a_move_are_told_in_that_order() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = role(&e, acct, FolderRole::Inbox).await;
    let other = folder(&e, acct, inbox, "Other").await;
    let a = append(&e, acct, inbox, Flags::default()).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let reg = register(&mut ol, 1, ALL_OBJECT, None).await;
    e.state.store.set_flags(acct, a, Flags::SEEN, None).await.unwrap();
    e.state.store.move_item(acct, a, other).await.unwrap();
    let notes = pending(&mut ol).await;
    let (fi, fo, ma) = (fid_for_folder_row(inbox), fid_for_folder_row(other), mid_for_item_row(a));
    assert_eq!(of(&notes, reg), vec![(MESSAGE | MODIFIED, vec![fi, ma]), (MESSAGE | MOVED, vec![fo, ma, fi, ma])], "{notes:?}");
}

#[tokio::test]
async fn folder_and_message_registrations_hear_what_exchange_gives_them() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = role(&e, acct, FolderRole::Inbox).await;
    let to = folder(&e, acct, inbox, "To").await;
    let third = folder(&e, acct, inbox, "Third").await;
    let a = append(&e, acct, inbox, Flags::default()).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let (fi, ft, ma) = (fid_for_folder_row(inbox), fid_for_folder_row(to), mid_for_item_row(a));
    let none = StoreId::new(0, 0);
    let from_reg = register(&mut ol, 1, ALL_OBJECT, Some((fi, none))).await;
    let to_reg = register(&mut ol, 2, ALL_OBJECT, Some((ft, none))).await;
    let third_reg = register(&mut ol, 3, ALL_OBJECT, Some((fid_for_folder_row(third), none))).await;
    let msg_reg = register(&mut ol, 4, ALL_OBJECT, Some((fi, ma))).await;

    e.state.store.set_flags(acct, a, Flags::SEEN, None).await.unwrap();
    let notes = pending(&mut ol).await;
    assert_eq!(of(&notes, msg_reg), vec![(MESSAGE | MODIFIED, vec![fi, ma])], "{notes:?}");
    assert_eq!(of(&notes, from_reg), vec![], "{notes:?}");

    e.state.store.move_item(acct, a, to).await.unwrap();
    let notes = pending(&mut ol).await;
    let moved = vec![(MESSAGE | MOVED, vec![ft, ma, fi, ma])];
    for h in [from_reg, to_reg, msg_reg] {
        assert_eq!(of(&notes, h), moved, "{notes:?}");
    }
    assert_eq!(of(&notes, third_reg), vec![], "{notes:?}");
}

/// A message and a folder that a cached Outlook created have ids of its own range; notifications name those, as the
/// tables and the sync stream do, and a registration on such a message is one on the message.
#[tokio::test]
async fn notifications_name_the_ids_the_client_gave() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = role(&e, acct, FolderRole::Inbox).await;
    let to = folder(&e, acct, inbox, "To").await;
    let a = append(&e, acct, inbox, Flags::default()).await;
    let identity = crate::ids::MailboxIdentity::new(acct, ALICE, "Alice Example", "mail.example.test");
    let key = crate::pv::xid(&identity.repl_guid, 0x1234);
    e.state.store.set_item_identity(acct, a, &key, &key, &[]).await.unwrap();
    let key = crate::pv::xid(&identity.repl_guid, 0x1235);
    e.state.store.set_folder_identity(acct, to, &key, &key, &[]).await.unwrap();
    let (mine, my_folder) = (StoreId::new(1, 0x1234), StoreId::new(1, 0x1235));
    let fi = fid_for_folder_row(inbox);
    let mut ol = Ol::start(&e, ALICE).await;
    let mut req = open_folder(0, 6, fi);
    req.extend(open_message(6, 7, fi, mine));
    ol.exec(req).await;
    let msg_reg = register(&mut ol, 1, MOVED, Some((fi, mine))).await;
    e.state.store.move_item(acct, a, to).await.unwrap();
    let notes = pending(&mut ol).await;
    assert_eq!(of(&notes, msg_reg), vec![(MESSAGE | MOVED, vec![my_folder, mine, fi, mine])], "{notes:?}");
}

#[tokio::test]
async fn folder_rops_are_told_as_copied_and_moved() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = role(&e, acct, FolderRole::Inbox).await;
    let a = folder(&e, acct, inbox, "A").await;
    let b = folder(&e, acct, inbox, "B").await;
    let c = folder(&e, acct, a, "C").await;
    append(&e, acct, c, Flags::default()).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let reg = register(&mut ol, 1, ALL_OBJECT, None).await;
    let table = table_of(&mut ol, 3, b).await;
    let mut req = open_folder(0, 5, fid_for_folder_row(a));
    req.extend(open_folder(0, 6, fid_for_folder_row(b)));
    ol.exec(req).await;
    pending(&mut ol).await;
    let (fa, fb, fc) = (fid_for_folder_row(a), fid_for_folder_row(b), fid_for_folder_row(c));
    // RopCopyFolder / RopMoveFolder of C, from the folder in slot 5 to the one in slot 6.
    let folder_rop = |rop: u8, fid: StoreId, name: &str| {
        let mut w = Writer::new();
        w.u8(rop).u8(0).u8(5).u8(6).u8(0);
        if rop == id::COPY_FOLDER {
            w.u8(1);
        }
        w.u8(1);
        fid.write(&mut w);
        w.utf16z(name);
        w.into_vec()
    };

    let notes = run(&mut ol, folder_rop(id::COPY_FOLDER, fc, "Copy")).await;
    let copy = e.state.store.folders(acct).await.unwrap().into_iter().find(|f| f.display_name == "Copy").unwrap().id;
    let copy = fid_for_folder_row(copy);
    assert!(of(&notes, reg).contains(&(COPIED, vec![copy, fb, fc, fa])), "{notes:?}");
    assert!(!of(&notes, reg).iter().any(|n| n.1[0] == copy && n.0 == CREATED), "{notes:?}");
    assert!(notes.iter().any(|n| n.handle == table && n.event == ROW_ADDED && n.ids[0] == copy), "{notes:?}");

    let notes = run(&mut ol, folder_rop(id::MOVE_FOLDER, fc, "C")).await;
    assert!(of(&notes, reg).contains(&(MOVED, vec![fc, fb, fc, fa])), "{notes:?}");
    assert!(notes.iter().any(|n| n.handle == table && n.event == ROW_ADDED && n.ids[0] == fc), "{notes:?}");
}

/// RopDeleteMessages is a soft delete: a move to Recoverable Items\Deletions.
#[tokio::test]
async fn a_soft_delete_is_a_move_to_recoverable_items() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = role(&e, acct, FolderRole::Inbox).await;
    let a = append(&e, acct, inbox, Flags::default()).await;
    let mut ol = Ol::start(&e, ALICE).await;
    let reg = register(&mut ol, 1, ALL_OBJECT, None).await;
    let fi = fid_for_folder_row(inbox);
    let mut req = open_folder(0, 2, fi);
    let mut dm = Writer::new();
    dm.u8(id::DELETE_MESSAGES).u8(0).u8(2).u8(0).u8(0);
    dm.bytes(&mid_list(&[mid_for_item_row(a)]));
    req.extend(dm.into_vec());
    ol.exec(req).await;
    let gone = e.state.store.item(acct, a).await.unwrap().folder_id;
    let notes = pending(&mut ol).await;
    let ma = mid_for_item_row(a);
    assert_eq!(of(&notes, reg), vec![(MESSAGE | MOVED, vec![fid_for_folder_row(gone), ma, fi, ma])], "{notes:?}");
}

/// The IPM subtree's table as Outlook's folder pane has it, with `PidTagSubfolders` in its rows.
async fn subtree_table(ol: &mut Ol<'_>) -> u32 {
    let mut req = open_folder(0, 7, ol.fids[3]);
    req.extend(hierarchy_table(7, 8, 0x04));
    req.extend(set_columns(8, &[PropTag::new(0x6748, pt::I8), PropTag::new(0x360A, pt::BOOLEAN)]));
    req.extend(query_rows(8, true, 200));
    ol.exec(req).await;
    ol.hs[8]
}

/// `PidTagSubfolders` in the rows the table's RowModified notifications carry for the folder.
fn subfolders(notes: &[Note], table: u32, folder: i64) -> Vec<bool> {
    let fid = fid_for_folder_row(folder);
    notes.iter().filter(|n| n.handle == table && n.event == ROW_MODIFIED && n.ids[0] == fid).map(|n| *n.row.last().unwrap() != 0).collect()
}

/// FolderModifiedEvent: RowModified in the hierarchy table and ObjectModified to the parent's registrations. The old server
/// told nothing, and a folder moved under a folder without subfolders could not be reached in online mode Outlook.
#[tokio::test]
async fn the_parents_rows_follow_their_subfolders() {
    let e = env().await;
    let acct = account_id(&e, ALICE).await;
    let inbox = role(&e, acct, FolderRole::Inbox).await;
    let deleted = role(&e, acct, FolderRole::DeletedItems).await;
    let a = folder(&e, acct, inbox, "A").await;
    let b = folder(&e, acct, inbox, "B").await;
    let c = folder(&e, acct, a, "C").await;
    let mut ol = Ol::start(&e, ALICE).await;
    let table = subtree_table(&mut ol).await;
    let store_reg = register(&mut ol, 1, ALL_OBJECT, None).await;
    let none = StoreId::new(0, 0);
    let a_reg = register(&mut ol, 2, ALL_OBJECT, Some((fid_for_folder_row(a), none))).await;
    let b_reg = register(&mut ol, 3, ALL_OBJECT, Some((fid_for_folder_row(b), none))).await;
    pending(&mut ol).await;
    let modified = |notes: &[Note], reg: u32, f: i64| of(notes, reg).contains(&(MODIFIED, vec![fid_for_folder_row(f)]));

    // Moved under a folder without subfolders; the old parent's last child goes.
    e.state.store.update_folder(acct, c, None, Some(b)).await.unwrap();
    let notes = pending(&mut ol).await;
    assert_eq!(subfolders(&notes, table, b), [true], "{notes:?}");
    assert_eq!(subfolders(&notes, table, a), [false], "{notes:?}");
    for (reg, f) in [(store_reg, a), (store_reg, b), (a_reg, a), (b_reg, b)] {
        assert!(modified(&notes, reg, f), "{notes:?}");
    }
    assert!(!modified(&notes, a_reg, b), "{notes:?}");

    let d = folder(&e, acct, a, "D").await;
    let notes = pending(&mut ol).await;
    assert_eq!(subfolders(&notes, table, a), [true], "created: {notes:?}");
    assert!(modified(&notes, a_reg, a), "{notes:?}");

    e.state.store.delete_folder(acct, d).await.unwrap();
    let notes = pending(&mut ol).await;
    assert_eq!(subfolders(&notes, table, a), [false], "deleted: {notes:?}");
    assert!(modified(&notes, a_reg, a), "{notes:?}");

    // RopCopyFolder of C into A.
    let mut req = open_folder(0, 5, fid_for_folder_row(b));
    req.extend(open_folder(0, 6, fid_for_folder_row(a)));
    ol.exec(req).await;
    let mut cp = Writer::new();
    cp.u8(id::COPY_FOLDER).u8(0).u8(5).u8(6).u8(0).u8(1).u8(1);
    fid_for_folder_row(c).write(&mut cp);
    cp.utf16z("Copy");
    let notes = run(&mut ol, cp.into_vec()).await;
    assert_eq!(subfolders(&notes, table, a), [true], "copied: {notes:?}");
    assert!(modified(&notes, a_reg, a), "{notes:?}");

    // Moved to Deleted Items: the last child leaves B.
    e.state.store.update_folder(acct, c, None, Some(deleted)).await.unwrap();
    let notes = pending(&mut ol).await;
    assert_eq!(subfolders(&notes, table, b), [false], "{notes:?}");
    assert_eq!(subfolders(&notes, table, deleted), [true], "{notes:?}");
    assert!(modified(&notes, b_reg, b) && modified(&notes, store_reg, deleted), "{notes:?}");
}
