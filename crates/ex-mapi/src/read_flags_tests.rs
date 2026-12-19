//! RopSetReadFlags: the messages named (those of the folder, once each time they are named), or every message of the
//! folder when none is named; one change number per message that changed and none for one that did not.

use crate::ids::{StoreId, mid_for_item_row};
use crate::ropids as id;
use crate::scenario_tests::{ALICE, Ol, account_id, hdr, inbox_row, mail, open_folder};
use crate::tests::env;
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
