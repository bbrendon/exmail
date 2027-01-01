//! RopSetReadFlags: the messages named (those of the folder, once each time they are named), or every message of the
//! folder when none is named; one change number per message that changed and none for one that did not.

use crate::ids::{StoreId, mid_for_item_row};
use crate::ropids as id;
use crate::scenario_tests::{ALICE, BOB, Ol, account_id, hdr, inbox_row, mail, open_folder, open_message};
use crate::tests::{Env, env};
use crate::wire::Writer;
use ex_store::{Flags, FolderRole, NewMessage};

fn set_read_flags(idx: u8, flags: u8, ids: &[StoreId]) -> Vec<u8> {
    let mut w = Writer::new();
    hdr(&mut w, id::SET_READ_FLAGS, idx, None);
    w.u8(0).u8(flags).u16(ids.len() as u16);
    for i in ids {
        i.write(&mut w);
    }
    w.into_vec()
}

#[tokio::test]
async fn set_read_flags_by_id_and_for_the_whole_folder() {
    let e = env().await;
    let store = &e.state.store;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let archive = store.folder_by_role(acct, FolderRole::Archive).await.unwrap().id;
    let mut m = Vec::new();
    for n in 0..6 {
        m.push(store.append_message(acct, inbox, &mail("Dave <dave@example.test>", "alice@example.test", &format!("Report {n}"), "x"), Flags::default(), &[], None).await.unwrap().id);
    }
    let elsewhere = store.append_message(acct, archive, &mail("Dave <dave@example.test>", "alice@example.test", "Elsewhere", "x"), Flags::default(), &[], None).await.unwrap().id;
    let fai = store.create_message(acct, inbox, NewMessage { item_class: "IPM.Configuration.T".into(), subject: "cfg".into(), associated: true, ..Default::default() }).await.unwrap().id;
    let seen = |id: i64| {
        let store = store.clone();
        async move { store.item(acct, id).await.unwrap().flags.contains(Flags::SEEN) }
    };
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, ol.inbox())).await;

    // By id: a message named twice is changed once, a message of another folder and an unknown one are left alone.
    let ids = [mid_for_item_row(m[0]), mid_for_item_row(m[1]), mid_for_item_row(m[1]), mid_for_item_row(elsewhere), mid_for_item_row(999_999_999)];
    let before = store.modseq(acct).await.unwrap();
    let out = ol.exec(set_read_flags(1, 0, &ids)).await;
    assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), 0, "{out:?}");
    assert_eq!(out[6], 0, "not a partial completion");
    assert_eq!([seen(m[0]).await, seen(m[1]).await, seen(m[2]).await, seen(elsewhere).await], [true, true, false, false]);
    // Each message that changed has its own change number, in the order the client named them; the others keep theirs.
    let (c0, c1) = (store.item(acct, m[0]).await.unwrap().modseq, store.item(acct, m[1]).await.unwrap().modseq);
    assert!(before < c0 && c0 < c1, "{before} {c0} {c1}");
    assert!(store.item(acct, m[2]).await.unwrap().modseq <= before);

    // rfClearReadFlag (0x04) clears the flag; a message that is unread already does not change.
    let before = store.modseq(acct).await.unwrap();
    ol.exec(set_read_flags(1, 0x04, &[mid_for_item_row(m[0]), mid_for_item_row(m[2])])).await;
    assert_eq!([seen(m[0]).await, seen(m[1]).await, seen(m[2]).await], [false, true, false]);
    assert_eq!(store.modseq(acct).await.unwrap(), before + 1, "one message changed");

    // No id: every message of the folder (not the FAI, not the other folder's).
    ol.exec(set_read_flags(1, 0, &[])).await;
    for id in &m {
        assert!(seen(*id).await);
    }
    assert!(!seen(elsewhere).await);
    assert!(!seen(fai).await);
    ol.exec(set_read_flags(1, 0x04, &[])).await;
    for id in &m {
        assert!(!seen(*id).await);
    }
}

// ---- receipt flags. --------------------------------------------------------

const PENDING: Flags = Flags(Flags::READ_RECEIPT_PENDING.0 | Flags::NOT_READ_RECEIPT_PENDING.0);
const NOT_SUPPORTED: u32 = 0x8004_0102;
const INVALID_PARAMETER: u32 = 0x8007_0057;

/// A message in the inbox of Alice whose sender (Bob) asks for receipts.
async fn asking(e: &Env, n: usize, flags: Flags) -> i64 {
    let acct = account_id(e, ALICE).await;
    let inbox = inbox_row(e, acct).await;
    let raw = String::from_utf8(mail(BOB, ALICE, &format!("Asks {n}"), "x")).unwrap().replacen("\r\n", &format!("\r\nDisposition-Notification-To: {BOB}\r\n"), 1);
    e.state.store.append_message(acct, inbox, raw.as_bytes(), flags, &[], None).await.unwrap().id
}

async fn receipts(e: &Env) -> usize {
    let bob = account_id(e, BOB).await;
    let inbox = inbox_row(e, bob).await;
    e.state.store.changes(bob, inbox, 0).await.unwrap().changed.len()
}

/// `(flags, modseq, change_cn, read_cn)` of a message of Alice.
async fn state(e: &Env, id: i64) -> (Flags, i64, i64, i64) {
    let acct = account_id(e, ALICE).await;
    let i = e.state.store.item_ics(acct, id).await.unwrap();
    (i.item.flags, i.item.modseq, i.meta.change_cn, i.meta.read_cn)
}

/// RopSetMessageReadFlag on a freshly opened message; returns `(result, ReadStatusChanged)`.
async fn read_flag(ol: &mut Ol<'_>, id: i64, flags: u8) -> (u32, Option<u8>) {
    let mut req = open_message(1, 2, ol.inbox(), mid_for_item_row(id));
    let mut w = Writer::new();
    w.u8(id::SET_MESSAGE_READ_FLAG).u8(0).u8(2).u8(2).u8(flags);
    let w = w.into_vec();
    ol.exec(std::mem::take(&mut req)).await;
    let out = ol.exec(w).await;
    assert_eq!(out[0], id::SET_MESSAGE_READ_FLAG, "{out:02x?}");
    let code = u32::from_le_bytes(out[2..6].try_into().unwrap());
    (code, (code == 0).then(|| out[6]))
}

#[tokio::test]
async fn pending_flags_only_clear_the_pending_receipts() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, ol.inbox())).await;
    // 0x60 as Outlook sends it; 0x20 and 0x40 clear one each. Nothing else changes: no change number, no receipt.
    for (n, rop, left) in [(0, 0x60, Flags(0)), (1, 0x20, Flags::NOT_READ_RECEIPT_PENDING), (2, 0x40, Flags::READ_RECEIPT_PENDING), (3, 0x21, Flags::NOT_READ_RECEIPT_PENDING)] {
        let m = asking(&e, n, PENDING).await;
        let before = state(&e, m).await;
        let acct = account_id(&e, ALICE).await;
        let modseq = e.state.store.modseq(acct).await.unwrap();
        assert_eq!(read_flag(&mut ol, m, rop).await, (0, Some(0)), "{rop:#x}");
        let after = state(&e, m).await;
        assert_eq!(after, (left, before.1, before.2, before.3), "{rop:#x}");
        assert_eq!(e.state.store.modseq(acct).await.unwrap(), modseq, "{rop:#x}");
    }
    assert_eq!(receipts(&e).await, 0);
    // Without pending receipts nothing happens at all.
    let m = asking(&e, 4, Flags(0)).await;
    let before = state(&e, m).await;
    assert_eq!(read_flag(&mut ol, m, 0x60).await, (0, Some(0)));
    assert_eq!(state(&e, m).await, before);
}

#[tokio::test]
async fn read_flags_send_receipts_as_exchange_does() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, ol.inbox())).await;

    // 0x10: the receipt goes out, the read state and change number stay.
    let m = asking(&e, 0, PENDING).await;
    let before = state(&e, m).await;
    assert_eq!(read_flag(&mut ol, m, 0x10).await, (0, Some(0)));
    assert_eq!(state(&e, m).await, (Flags(0), before.1, before.2, before.3));
    assert_eq!(receipts(&e).await, 1);

    // 0x00 on a message that is read already: the receipt goes out.
    let m = asking(&e, 1, PENDING.with(Flags::SEEN)).await;
    let before = state(&e, m).await;
    assert_eq!(read_flag(&mut ol, m, 0).await, (0, Some(0)));
    assert_eq!(state(&e, m).await, (Flags::SEEN, before.1, before.2, before.3));
    assert_eq!(receipts(&e).await, 2);

    // 0x01 marks read and drops the pending receipts; 0x04 marks unread and keeps them. No receipt. The answer says
    // "unchanged" (lab) even when the read state changed.
    let m = asking(&e, 2, PENDING).await;
    assert_eq!(read_flag(&mut ol, m, 0x01).await, (0, Some(0)));
    assert_eq!(state(&e, m).await.0, Flags::SEEN);
    let m = asking(&e, 3, PENDING.with(Flags::SEEN)).await;
    assert_eq!(read_flag(&mut ol, m, 0x04).await, (0, Some(0)));
    assert_eq!(state(&e, m).await.0, PENDING);
    // 0x05: unread, pending receipts dropped.
    assert_eq!(read_flag(&mut ol, m, 0x05).await, (0, Some(0)));
    assert_eq!(state(&e, m).await.0, Flags(0));
    assert_eq!(receipts(&e).await, 2);

    // The store's InvalidParameter is lost in a deferred call (lab: ecSuccess, nothing happens); unknown bits and
    // FolderMessageDialog are not supported.
    let m = asking(&e, 4, PENDING).await;
    for (rop, code) in [(0x11, 0), (0x30, 0), (0x02, NOT_SUPPORTED), (0x80, NOT_SUPPORTED)] {
        assert_eq!(read_flag(&mut ol, m, rop).await.0, code, "{rop:#x}");
        assert_eq!(state(&e, m).await.0, PENDING, "{rop:#x}");
    }
    assert_eq!(receipts(&e).await, 2);
}

#[tokio::test]
async fn set_read_flags_handles_pending_receipts() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, ol.inbox())).await;
    let a = asking(&e, 0, PENDING).await;
    let b = asking(&e, 1, PENDING.with(Flags::SEEN)).await;
    let acct = account_id(&e, ALICE).await;

    // 0x60 with no id: every message with a pending receipt, without a change.
    let modseq = e.state.store.modseq(acct).await.unwrap();
    let out = ol.exec(set_read_flags(1, 0x60, &[])).await;
    assert_eq!(out[2..7], [0, 0, 0, 0, 0], "{out:02x?}");
    assert_eq!([state(&e, a).await.0, state(&e, b).await.0], [Flags(0), Flags::SEEN]);
    assert_eq!(e.state.store.modseq(acct).await.unwrap(), modseq);

    // A bad combination fails the whole operation; unknown bits are not supported.
    let c = asking(&e, 2, PENDING).await;
    for (rop, code) in [(0x11, INVALID_PARAMETER), (0x80, NOT_SUPPORTED)] {
        let out = ol.exec(set_read_flags(1, rop, &[mid_for_item_row(c)])).await;
        assert_eq!(u32::from_le_bytes(out[2..6].try_into().unwrap()), code, "{out:02x?}");
        assert_eq!(state(&e, c).await.0, PENDING);
    }
    assert_eq!(receipts(&e).await, 0);

    // FolderMessageDialog is accepted here; the read state and the receipt.
    let out = ol.exec(set_read_flags(1, 0x02, &[mid_for_item_row(c)])).await;
    assert_eq!(out[2..7], [0, 0, 0, 0, 0], "{out:02x?}");
    assert_eq!(state(&e, c).await.0, Flags::SEEN);
    assert_eq!(receipts(&e).await, 1);
}

/// A new message: the flag applies to what the save stores.
#[tokio::test]
async fn read_flag_of_a_new_message() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, ol.inbox())).await;
    let mut w = Writer::new();
    w.u8(id::CREATE_MESSAGE).u8(0).u8(1).u8(2).u16(1252);
    ol.inbox().write(&mut w);
    w.u8(0);
    w.u8(id::SET_MESSAGE_READ_FLAG).u8(0).u8(2).u8(2).u8(0x04);
    w.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(2).u8(2).u8(0x0C);
    let out = ol.exec(w.into_vec()).await;
    let acct = account_id(&e, ALICE).await;
    let inbox = inbox_row(&e, acct).await;
    let items = e.state.store.changes(acct, inbox, 0).await.unwrap().changed;
    assert_eq!(items.len(), 1, "{out:02x?}");
    assert!(!items[0].flags.contains(Flags::SEEN));
}

/// As Outlook flags a message: RopSetMessageReadFlag 0x60, SetProperties and SaveChangesMessage in one request on the
/// open message. The read flag ROP changes nothing the save could trip over.
#[tokio::test]
async fn a_save_after_clearing_pending_receipts_succeeds() {
    let e = env().await;
    let mut ol = Ol::start(&e, ALICE).await;
    ol.exec(open_folder(0, 1, ol.inbox())).await;
    for (n, pending) in [(0, Flags(0)), (1, PENDING)] {
        let m = asking(&e, n, pending).await;
        let mut req = open_message(1, 2, ol.inbox(), mid_for_item_row(m));
        let last = req.len() - 9;
        req[last] = 1; // OpenModeFlags: ReadWrite (the byte before the message id)
        ol.exec(req).await;
        let mut w = Writer::new();
        w.u8(id::SET_MESSAGE_READ_FLAG).u8(0).u8(2).u8(2).u8(0x60);
        // PidTagFlagStatus = followupFlagged.
        w.u8(id::SET_PROPERTIES).u8(0).u8(2).u16(10).u16(1).u32(0x1090_0003).u32(2);
        w.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(2).u8(2).u8(0x0A);
        let out = ol.exec(w.into_vec()).await;
        assert_eq!(out[..7], [id::SET_MESSAGE_READ_FLAG, 2, 0, 0, 0, 0, 0], "{out:02x?}");
        assert_eq!(out[7..13], [id::SET_PROPERTIES, 2, 0, 0, 0, 0], "{out:02x?}");
        let saved = out.iter().rposition(|b| *b == id::SAVE_CHANGES_MESSAGE).unwrap();
        assert_eq!(out[saved..saved + 6], [id::SAVE_CHANGES_MESSAGE, 2, 0, 0, 0, 0], "{out:02x?}");
        let flags = state(&e, m).await.0;
        assert!(flags.contains(Flags::FLAGGED) && !flags.contains(Flags::SEEN), "{flags:?}");
        assert_eq!(flags.0 & PENDING.0, 0, "{flags:?}");
    }
    assert_eq!(receipts(&e).await, 0);
}
