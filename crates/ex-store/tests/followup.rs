//! The follow-up flag keeps its three states (not flagged, complete, flagged) and the properties Exchange writes for
//! each, whichever way the state is set (index bits or `set_follow_up`).

use chrono::{TimeZone, Utc};
use ex_store::followup::{COMPLETE, FLAGGED, FollowUp, NOT_FLAGGED};
use ex_store::{Flags, FolderRole, Store};

fn mime() -> Vec<u8> {
    b"From: A <a@example.com>\r\nTo: b@example.com\r\nSubject: Plan\r\nMessage-ID: <1@example.com>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nBody\r\n".to_vec()
}

fn int_prop(overlay: &[ex_store::PropBlob], id: u16) -> Option<i32> {
    overlay.iter().find(|b| (b.tag >> 16) as u16 == id).map(|b| i32::from_le_bytes(b.value[..4].try_into().unwrap()))
}

#[tokio::test]
async fn complete_flag_state_and_properties() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m = s.append_message(a.id, inbox.id, &mime(), Flags::default(), &[], None).await.unwrap();

    // Flagged through the bits (IMAP / ActiveSync): the default properties follow.
    let it = s.set_flags(a.id, m.id, m.flags.with(Flags::FLAGGED), None).await.unwrap();
    assert_eq!(it.flags.follow_up_status(), FLAGGED);
    assert_eq!(int_prop(&s.item_overlay(a.id, m.id).await.unwrap(), 0x1090), Some(2));

    // Complete with a time: \Flagged is off, FlagCompleteTime and the completion date are stored.
    let at = Utc.with_ymd_and_hms(2026, 12, 10, 15, 30, 0).unwrap();
    let it = s.set_follow_up(a.id, m.id, FollowUp::Complete { time: Some(at) }).await.unwrap();
    assert_eq!(it.flags.follow_up_status(), COMPLETE);
    assert!(!it.flags.contains(Flags::FLAGGED) && it.flags.contains(Flags::FLAG_COMPLETE));
    let overlay = s.item_overlay(a.id, m.id).await.unwrap();
    assert_eq!(int_prop(&overlay, 0x1090), Some(1));
    assert_eq!(int_prop(&overlay, 0x1095), None, "the follow-up icon goes with the completion");
    let info = s.follow_up_info(a.id, &it).await;
    assert_eq!((info.status, info.complete_time), (COMPLETE, Some(at)));
    assert_eq!(info.complete_date, Some(Utc.with_ymd_and_hms(2026, 12, 10, 0, 0, 0).unwrap()));

    // An unrelated flag change keeps the complete state.
    let it = s.set_flags(a.id, m.id, it.flags.with(Flags::SEEN), None).await.unwrap();
    assert_eq!(it.flags.follow_up_status(), COMPLETE);
    // Flagging a complete message makes it flagged and not complete.
    let it = s.set_flags(a.id, m.id, it.flags.with(Flags::FLAGGED), None).await.unwrap();
    assert_eq!(it.flags.follow_up_status(), FLAGGED);
    assert!(!it.flags.contains(Flags::FLAG_COMPLETE));
    assert_eq!(s.follow_up_info(a.id, &it).await.complete_time, None);

    // Cleared: no property is left.
    let it = s.set_follow_up(a.id, m.id, FollowUp::Clear).await.unwrap();
    assert_eq!(it.flags.follow_up_status(), NOT_FLAGGED);
    assert_eq!(int_prop(&s.item_overlay(a.id, m.id).await.unwrap(), 0x1090), None);
}

#[tokio::test]
async fn flag_dates_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m = s.append_message(a.id, inbox.id, &mime(), Flags::default(), &[], None).await.unwrap();
    let due = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
    let it = s.set_follow_up(a.id, m.id, FollowUp::Flagged { start: None, due: Some(due) }).await.unwrap();
    let info = s.follow_up_info(a.id, &it).await;
    assert_eq!((info.status, info.due, info.start), (FLAGGED, Some(due), None));
}

#[tokio::test]
async fn set_flags_many_writes_the_detail_properties() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap();
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let m1 = s.append_message(a.id, inbox.id, &mime(), Flags::default(), &[], None).await.unwrap();
    let m2 = s.append_message(a.id, inbox.id, &mime(), Flags::default(), &[], None).await.unwrap();
    s.set_flags_many(a.id, &[(m1.id, Flags::FLAGGED), (m2.id, Flags::FLAG_COMPLETE.with(Flags::SEEN))]).await.unwrap();
    assert_eq!(int_prop(&s.item_overlay(a.id, m1.id).await.unwrap(), 0x1090), Some(2));
    let o2 = s.item_overlay(a.id, m2.id).await.unwrap();
    assert_eq!(int_prop(&o2, 0x1090), Some(1));
    let it2 = s.item(a.id, m2.id).await.unwrap();
    assert!(s.follow_up_info(a.id, &it2).await.complete_time.is_some());
    // Clearing removes them.
    s.set_flags_many(a.id, &[(m1.id, Flags::default())]).await.unwrap();
    assert_eq!(int_prop(&s.item_overlay(a.id, m1.id).await.unwrap(), 0x1090), None);
}
