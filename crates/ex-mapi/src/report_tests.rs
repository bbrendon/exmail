//! A disposition report a MAPI client submits (Outlook answering a read receipt request itself): the properties and the
//! TransportSend as Outlook sent them.

use crate::ids::{fid_for_folder_row, mid_for_item_row};
use crate::ropids as id;
use crate::scenario_tests::{ALICE, BOB, Ol, account_id, create_message, inbox_row, mail, modify_recipients, open_message, set_props, simple};
use crate::tests::env;
use ex_rules::props::{PropTag, PropValue, pt};
use ex_store::{Flags, FolderRole};

fn outlook_report(class: &str) -> Vec<(PropTag, PropValue)> {
    let text = |i: u16, v: &str| (PropTag::new(i, pt::UNICODE), PropValue::Unicode(v.into()));
    let bin = |i: u16, v: &[u8]| (PropTag::new(i, pt::BINARY), PropValue::Binary(v.to_vec()));
    let time = |i: u16| (PropTag::new(i, pt::SYSTIME), PropValue::SysTime(crate::pv::filetime(chrono::Utc::now())));
    vec![
        text(0x001A, class),
        bin(0x0025, &[0xF4, 0x6C, 0xCD, 0xCE]),
        time(0x0032),
        text(0x0049, "rr1 receipt"),
        text(0x0070, "rr1 receipt"),
        time(0x004E),
        text(0x0080, "displayed"),
        text(0x0081, "manual-action/MDN-sent-manually"),
        text(0x1001, "Message was read on:"),
        text(0x1042, "<rr1-receipt@x.test>"),
        text(0x003D, if class.ends_with("IPNNRN") { "Not read: " } else { "Read: " }),
        text(0x0E1D, "rr1 receipt"),
    ]
}

#[tokio::test]
async fn a_submitted_report_stays_a_report_inside_and_outside_and_only_one_receipt_goes_out() {
    let e = env().await;
    let store = e.state.store.clone();
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    // The message Bob asked a receipt for, still pending.
    let inbox = inbox_row(&e, alice).await;
    let asked = mail("Bob <bob@example.test>", ALICE, "rr1 receipt", "x");
    let asked = [&b"Disposition-Notification-To: <bob@example.test>\r\n"[..], &asked].concat();
    let original = store.append_message(alice, inbox, &asked, Flags::READ_RECEIPT_PENDING.with(Flags::NOT_READ_RECEIPT_PENDING), &[], None).await.unwrap().id;

    let mut ol = Ol::start(&e, ALICE).await;
    // Outlook drops the store's own receipt first (rfClearNotifyRead | rfClearNotifyUnread), then sends its report.
    ol.exec(open_message(0, 1, fid_for_folder_row(inbox), mid_for_item_row(original))).await;
    ol.exec(vec![id::SET_MESSAGE_READ_FLAG, 0, 1, 1, 0x60]).await;
    let outbox = store.folder_by_role(alice, FolderRole::Outbox).await.unwrap().id;
    for (class, to) in [("REPORT.IPM.Note.IPNRN", BOB), ("REPORT.IPM.Note.IPNNRN", BOB), ("REPORT.IPM.Note.IPNRN", "carol@remote.test")] {
        let mut req = create_message(0, 1, fid_for_folder_row(outbox));
        req.extend(set_props(1, &outlook_report(class)));
        req.extend(modify_recipients(1, &[(0, 1, "Asker", to)]));
        req.extend(simple(id::TRANSPORT_SEND, 1, &[]));
        ol.exec(req).await;
    }
    assert!(!store.item(alice, original).await.unwrap().flags.contains(Flags::READ_RECEIPT_PENDING), "the store owes no receipt");

    let bob_inbox = inbox_row(&e, bob).await;
    let mut got = Vec::new();
    for _ in 0..60 {
        got = store.items(bob, bob_inbox).await.unwrap();
        if got.len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let mut classes: Vec<&str> = got.iter().map(|i| i.item_class.as_str()).collect();
    classes.sort_unstable();
    assert_eq!(classes, ["REPORT.IPM.Note.IPNNRN", "REPORT.IPM.Note.IPNRN"]);
    let read = got.iter().find(|i| i.item_class.ends_with(".IPNRN")).unwrap();
    let raw = String::from_utf8(store.item_content(read).await.unwrap()).unwrap();
    for part in [
        "report-type=disposition-notification",
        "Subject: Read: rr1 receipt\r\n",
        "Thread-Topic: rr1 receipt\r\n",
        "In-Reply-To: <rr1-receipt@x.test>",
        "Return-Path: <>",
        "was read on",
        "Content-Type: message/disposition-notification",
        "Final-recipient: RFC822; alice@example.test",
        "Disposition: automatic-action/MDN-sent-automatically; displayed",
        "X-MSExch-Correlation-Key: 9GzNzg==",
    ] {
        assert!(raw.contains(part), "{part}: {raw}");
    }
    let tags: Vec<u32> = store.item_overlay(bob, read.id).await.unwrap().iter().map(|p| p.tag >> 16).collect();
    for tag in [0x0025, 0x0032, 0x0049, 0x004E, 0x0070, 0x0080, 0x0081, 0x1001] {
        assert!(tags.contains(&tag), "{tag:04X} {tags:X?}");
    }

    // The external recipient's copy waits in the transport queue, as a report with the null reverse path.
    let mut queued = String::new();
    for f in std::fs::read_dir(ex_smtp::queue_dir(&e.state)).unwrap() {
        queued.push_str(&String::from_utf8_lossy(&std::fs::read(f.unwrap().path()).unwrap()));
    }
    assert!(queued.contains("report-type=disposition-notification") && queued.contains("\"sender\":\"\""), "{queued}");
}
