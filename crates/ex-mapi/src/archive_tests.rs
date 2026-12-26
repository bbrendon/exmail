//! RopLogon on the In-Place Archive: `<owner legacyDN>/guid=<ArchiveGuid>` (analysis/105-archive-trace.md section 6).

use crate::props::ec;
use crate::ptags as t;
use crate::ropids as id;
use crate::scenario_tests::*;
use crate::tests::env;
use crate::wire::{Reader, Writer};
use ex_core::ids::legacy_dn;
use uuid::Uuid;

fn logon(lid: u8, out_idx: u8, essdn: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(id::LOGON).u8(lid).u8(out_idx).u8(1).u32(0x0100_0000).u32(0);
    w.u16(essdn.len() as u16 + 1).cstr(essdn);
    w.into_vec()
}

/// The same request, for logon `lid` (every ROP carries its LogonId right after the RopId).
fn at(lid: u8, mut rop: Vec<u8>) -> Vec<u8> {
    rop[1] = lid;
    rop
}

fn code(out: &[u8]) -> u32 {
    Rsp::next(&mut Reader::new(out), id::LOGON).code
}

#[tokio::test]
async fn archive_logon_by_guid_dn() {
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let bob = account_id(&e, BOB).await;
    let guid: Uuid = "3443e5de-61e4-4473-b2dc-95668302833b".parse().unwrap();
    let link = s.enable_archive(alice, Some(guid), "Online Archive").await.unwrap();
    let dn = format!("{}/guid={guid}", legacy_dn(ALICE));

    // the owner opens it; the Inbox it sees is the archive's, not the primary's
    let mut ol = Ol::start(&e, ALICE).await;
    let out = ol.exec(logon(1, 5, &dn)).await;
    assert_eq!(code(&out), 0);
    let _ = link;
    // the case of /GUID= does not matter
    let upper = dn.replace("/guid=", "/GUID=");
    assert_eq!(code(&ol.exec(logon(2, 6, &upper)).await), 0);
    // ArchiveStatus is Active after the first logon
    assert!(s.attrs(alice).await.unwrap().iter().any(|a| a.name == ex_store::archive::ARCHIVE_ACTIVE_ATTR));
    // a GUID that is not the user's archive: ecUnknownUser
    let other = format!("{}/guid={}", legacy_dn(ALICE), Uuid::new_v4());
    assert_eq!(code(&ol.exec(logon(3, 7, &other)).await), ec::UNKNOWN_USER);
    // a GUID that is no GUID stays part of the DN: nobody owns it
    assert_eq!(code(&ol.exec(logon(3, 7, &format!("{}/guid=zz", legacy_dn(ALICE)))).await), ec::UNKNOWN_USER);
    // another user cannot open it: ecLoginPerm
    let mut b = Ol::start(&e, BOB).await;
    assert_eq!(code(&b.exec(logon(1, 5, &dn)).await), ec::LOGIN_PERM);
    // disabled: gone
    s.disable_archive(alice).await.unwrap();
    assert_eq!(code(&ol.exec(logon(4, 8, &dn)).await), ec::UNKNOWN_USER);
    let _ = bob;
}

/// A cross-store copy into the archive (Outlook, cached mode): the sender comes as name, one-off entry id, search key
/// and SMTP address, without PidTagSentRepresentingEmailAddress. The copy keeps that sender, not the mailbox's.
#[tokio::test]
async fn a_message_copied_into_the_archive_keeps_its_smtp_sender() {
    use crate::ids::fid_for_folder_row;
    use crate::props::{PropTag, PropValue, pt};
    use crate::pv;
    use ex_store::FolderRole;
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let guid: Uuid = "3443e5de-61e4-4473-b2dc-95668302833b".parse().unwrap();
    let link = s.enable_archive(alice, Some(guid), "Online Archive").await.unwrap();
    let dn = format!("{}/guid={guid}", legacy_dn(ALICE));
    let mut ol = Ol::start(&e, ALICE).await;
    assert_eq!(code(&ol.exec(logon(1, 5, &dn)).await), 0);
    let inbox_row = s.folder_by_role(link.archive_id, FolderRole::Inbox).await.unwrap().id;
    let inbox = fid_for_folder_row(inbox_row);
    let u = |id: u16, v: &str| (PropTag::new(id, pt::UNICODE), PropValue::Unicode(v.into()));
    let b = |id: u16, v: Vec<u8>| (PropTag::new(id, pt::BINARY), PropValue::Binary(v));
    let one_off = pv::one_off_entry_id("ZZ Safe", "SMTP", "zzsafe@example.com");
    let mut req = at(1, create_message(5, 6, inbox));
    req.extend(at(
        1,
        set_props(
            6,
            &[
                (t::MESSAGE_CLASS, PropValue::Unicode("IPM.Note".into())),
                (t::SUBJECT, PropValue::Unicode("ZZ moved in".into())),
                u(0x0042, "ZZ Safe"),
                b(0x0041, one_off.clone()),
                b(0x003B, b"SMTP:ZZSAFE@EXAMPLE.COM\0".to_vec()),
                u(0x5D02, "zzsafe@example.com"),
                u(0x0C1A, "ZZ Safe"),
                b(0x0C19, one_off),
                u(0x5D01, "zzsafe@example.com"),
            ],
        ),
    ));
    req.extend(at(1, save_changes(6, 6)));
    let _ = ol.exec(req).await;
    let rows = s.items(link.archive_id, inbox_row).await.unwrap();
    let it = rows.iter().find(|i| i.subject == "ZZ moved in").expect("the copy is saved in the archive");
    assert_eq!(it.from_addr, "zzsafe@example.com", "the sender, not the archive's address");
}

/// The archive's limit is `ArchiveQuota` (`Directory.CreateMailboxInfo`); a new message over it fails with
/// ecShutoffQuotaExceeded (`MapiMessage.ConfigureMessage` -> `Quota.CheckForOverQuota(StorageShutoff)`), while the owner's
/// primary mailbox keeps working. The logon of a user records `LastLogonTime` (`MapiLogon.UpdateLastLogonTime`), the
/// release of the logon object `LastLogoffTime`.
#[tokio::test]
async fn archive_over_its_quota_refuses_new_messages() {
    use crate::ids::fid_for_folder_row;
    use ex_store::FolderRole;
    let e = env().await;
    let s = &e.state.store;
    let alice = account_id(&e, ALICE).await;
    let guid: Uuid = "3443e5de-61e4-4473-b2dc-95668302833b".parse().unwrap();
    let link = s.enable_archive(alice, Some(guid), "Online Archive").await.unwrap();
    let dn = format!("{}/guid={guid}", legacy_dn(ALICE));
    let inbox_row = s.folder_by_role(link.archive_id, FolderRole::Inbox).await.unwrap().id;
    s.append_message(link.archive_id, inbox_row, b"From: a@example.test\r\nSubject: x\r\n\r\nx\r\n", ex_store::Flags::default(), &[], None).await.unwrap();
    s.set_attr(alice, ex_store::ARCHIVE_QUOTA_ATTR, "1", ex_store::Source::Local).await.unwrap();
    s.set_attr(alice, ex_store::ARCHIVE_WARNING_QUOTA_ATTR, "1", ex_store::Source::Local).await.unwrap();

    let mut ol = Ol::start(&e, ALICE).await;
    assert_eq!(code(&ol.exec(logon(1, 5, &dn)).await), 0);
    let mut cm = at(1, create_message(5, 6, fid_for_folder_row(inbox_row)));
    let out = ol.exec(std::mem::take(&mut cm)).await;
    assert_eq!(Rsp::next(&mut Reader::new(&out), id::CREATE_MESSAGE).code, 0x0000_04DD);
    // Primary: not over anything.
    let inbox = fid_for_folder_row(s.folder_by_role(alice, FolderRole::Inbox).await.unwrap().id);
    assert_eq!(Rsp::next(&mut Reader::new(&ol.exec(create_message(0, 7, inbox)).await), id::CREATE_MESSAGE).code, 0);
    // The logon was recorded on the archive mailbox, and the owner's own logon on the primary one.
    assert!(s.mailbox_activity(link.archive_id).await.unwrap().last_logon.is_some());
    assert!(s.mailbox_activity(alice).await.unwrap().last_logon.is_some());
}
