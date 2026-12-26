//! Calendar Logging: the previous versions of meeting items in Recoverable Items\Calendar Logging.

use chrono::{Duration, Utc};
use ex_rules::{
    props::{PropValue, Style},
    wire::Reader,
};
use ex_store::calendar_log::{ATTR_DISABLED, ATTR_QUOTA};
use ex_store::{FolderRole, Item, NamedPropKey, NewItem, Source, Store};
use serde_json::json;
use uuid::Uuid;

async fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    (dir, s)
}

const CALENDAR_ASSISTANT: Uuid = Uuid::from_u128(0x11000E07_B51B_40D6_AF21_CAA85EDAB1D0);

/// The `CalendarAssistant` property `lid` of an item, as `ex_rules` decodes it.
async fn stamp(s: &Store, account: i64, item: i64, lid: u32, ptype: u16) -> Option<PropValue> {
    let id = s
        .named_property_ids(
            account,
            &[NamedPropKey::Lid {
                guid: CALENDAR_ASSISTANT,
                lid,
            }],
            false,
        )
        .await
        .unwrap()[0]?;
    let blob = s
        .item_overlay(account, item)
        .await
        .unwrap()
        .into_iter()
        .find(|b| (b.tag >> 16) as u16 == id)?;
    PropValue::read(&mut Reader::new(&blob.value), ptype, Style::Nspi).ok()
}

async fn version(s: &Store, account: i64, item: i64) -> Option<i32> {
    match stamp(s, account, item, 22, 0x0003).await {
        Some(PropValue::I32(v)) => Some(v),
        _ => None,
    }
}

async fn trigger(s: &Store, account: i64, item: i64) -> Option<String> {
    match stamp(s, account, item, 6, 0x001F).await {
        Some(PropValue::Unicode(v)) => Some(v),
        _ => None,
    }
}

async fn logged(s: &Store, account: i64) -> Vec<Item> {
    let log = s.special_folder(account, "rcalendarlogging").await.unwrap();
    s.items(account, log.id).await.unwrap()
}

async fn meeting(s: &Store, account: i64, subject: &str, is_meeting: bool) -> Item {
    let cal = s
        .folder_by_role(account, FolderRole::Calendar)
        .await
        .unwrap();
    s.create_item(account, cal.id, NewItem {
        item_class: "IPM.Appointment".into(),
        subject: subject.into(),
        props: json!({"is_meeting": is_meeting, "start": "2027-01-04T09:00:00Z", "end": "2027-01-04T10:00:00Z", "body": {"text": "agenda"}, "attachments": [{"name": "a.txt"}]}),
        ..Default::default()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn an_update_of_a_meeting_logs_the_previous_version_with_its_metadata() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let cal = s.folder_by_role(a.id, FolderRole::Calendar).await.unwrap();
    let m = meeting(&s, a.id, "Planning", true).await;
    assert!(logged(&s, a.id).await.is_empty());

    let mut props = m.props.clone();
    props["start"] = json!("2027-01-04T10:00:00Z");
    s.update_props(a.id, m.id, "Planning (moved)", &props)
        .await
        .unwrap();

    let log = logged(&s, a.id).await;
    assert_eq!(log.len(), 1);
    let v1 = &log[0];
    // The stored version, without body and attachments, marked read, in the log folder only.
    assert_eq!(
        (v1.subject.as_str(), v1.item_class.as_str()),
        ("Planning", "IPM.Appointment")
    );
    assert_eq!(v1.props["start"], "2027-01-04T09:00:00Z");
    assert!(v1.props.get("body").is_none() && v1.props.get("attachments").is_none());
    assert!(v1.flags.contains(ex_store::Flags::SEEN));
    // It never stamped: logged as the created item, version 1.
    assert_eq!(
        (
            version(&s, a.id, v1.id).await,
            trigger(&s, a.id, v1.id).await.as_deref()
        ),
        (Some(1), Some("Create"))
    );
    // The live item carries the stamp of the update.
    let live = s.item(a.id, m.id).await.unwrap();
    assert_eq!(
        (live.subject.as_str(), live.folder_id),
        ("Planning (moved)", cal.id)
    );
    assert_eq!(
        (
            version(&s, a.id, m.id).await,
            trigger(&s, a.id, m.id).await.as_deref()
        ),
        (Some(2), Some("Update"))
    );
    // OriginalFolderId / OriginalEntryId are the 46 and 70 byte entry ids; the creation time is the item's.
    let Some(PropValue::Binary(folder)) = stamp(&s, a.id, v1.id, 7, 0x0102).await else {
        panic!("OriginalFolderId")
    };
    let Some(PropValue::Binary(entry)) = stamp(&s, a.id, v1.id, 23, 0x0102).await else {
        panic!("OriginalEntryId")
    };
    assert_eq!((folder.len(), entry.len()), (46, 70));
    assert!(
        matches!(stamp(&s, a.id, v1.id, 8, 0x0040).await, Some(PropValue::SysTime(t)) if t > 0)
    );
    assert!(
        matches!(stamp(&s, a.id, v1.id, 9, 0x0040).await, Some(PropValue::SysTime(t)) if t > 0)
    );
    assert!(matches!(
        stamp(&s, a.id, v1.id, 15, 0x001F).await,
        Some(PropValue::Unicode(_))
    ));

    // The next update logs the stamped version: version 2, trigger Update.
    s.update_props(a.id, m.id, "Planning (again)", &props)
        .await
        .unwrap();
    let log = logged(&s, a.id).await;
    assert_eq!(log.len(), 2);
    let v2 = log
        .iter()
        .find(|i| i.subject == "Planning (moved)")
        .unwrap();
    assert_eq!(
        (
            version(&s, a.id, v2.id).await,
            trigger(&s, a.id, v2.id).await.as_deref()
        ),
        (Some(2), Some("Update"))
    );
    assert_eq!(version(&s, a.id, m.id).await, Some(3));

    // An update that changes nothing is not a save.
    s.update_props(a.id, m.id, "Planning (again)", &props)
        .await
        .unwrap();
    assert_eq!(logged(&s, a.id).await.len(), 2);
}

#[tokio::test]
async fn an_appointment_without_attendees_is_stamped_but_not_copied() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let appt = meeting(&s, a.id, "Dentist", false).await;
    let mut props = appt.props.clone();
    props["start"] = json!("2027-01-05T09:00:00Z");
    s.update_props(a.id, appt.id, "Dentist 2", &props)
        .await
        .unwrap();
    assert!(logged(&s, a.id).await.is_empty());
    assert_eq!(
        (
            version(&s, a.id, appt.id).await,
            trigger(&s, a.id, appt.id).await.as_deref()
        ),
        (Some(2), Some("Update"))
    );
    // Other items are untouched: a message is neither stamped nor copied.
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let msg = s
        .append_message(
            a.id,
            inbox.id,
            b"From: a@example.com\r\nSubject: hi\r\n\r\nx\r\n",
            ex_store::Flags::default(),
            &[],
            None,
        )
        .await
        .unwrap();
    s.replace_message_content(
        a.id,
        msg.id,
        b"From: a@example.com\r\nSubject: hi 2\r\n\r\ny\r\n",
    )
    .await
    .unwrap();
    assert!(logged(&s, a.id).await.is_empty());
    assert!(s.item_overlay(a.id, msg.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn moves_and_deletes_of_calendar_items_are_logged() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let deleted = s
        .folder_by_role(a.id, FolderRole::DeletedItems)
        .await
        .unwrap();
    let m = meeting(&s, a.id, "Review", true).await;
    s.move_item(a.id, m.id, deleted.id).await.unwrap();
    let log = logged(&s, a.id).await;
    assert_eq!(log.len(), 1);
    assert_eq!(
        (
            log[0].subject.as_str(),
            trigger(&s, a.id, log[0].id).await.as_deref()
        ),
        ("Review", Some("Create"))
    );
    assert_eq!(
        trigger(&s, a.id, m.id).await.as_deref(),
        Some("MoveToDeletedItems")
    );
    assert!(matches!(
        stamp(&s, a.id, m.id, 21, 0x0003).await,
        Some(PropValue::I32(0))
    ));

    // A hard delete copies the version before and, no hold applying, the stamped version after.
    let before = logged(&s, a.id).await.len();
    s.delete_item(a.id, m.id).await.unwrap();
    let log = logged(&s, a.id).await;
    assert_eq!(log.len(), before + 2);
    let mut triggers = Vec::new();
    for i in &log {
        triggers.push(trigger(&s, a.id, i.id).await.unwrap());
    }
    assert_eq!(triggers.iter().filter(|t| *t == "HardDelete").count(), 1);
    // The copy of a message is the same (a meeting message).
    let inbox = s.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let req = s
        .create_item(
            a.id,
            inbox.id,
            NewItem {
                item_class: "IPM.Schedule.Meeting.Request".into(),
                subject: "Invite".into(),
                props: json!({}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    s.update_props(a.id, req.id, "Invite 2", &json!({"x": 1}))
        .await
        .unwrap();
    assert!(logged(&s, a.id).await.iter().any(|i| i.subject == "Invite"));
}

#[tokio::test]
async fn deleting_a_folder_logs_its_meetings_like_a_hard_delete_of_each() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let cal = s.folder_by_role(a.id, FolderRole::Calendar).await.unwrap();
    let sub = s
        .create_folder(a.id, cal.id, "Team", "IPF.Appointment")
        .await
        .unwrap();
    let sub2 = s
        .create_folder(a.id, sub.id, "Deep", "IPF.Appointment")
        .await
        .unwrap();
    for (f, subj) in [(sub.id, "Standup"), (sub2.id, "Offsite")] {
        s.create_item(a.id, f, NewItem { item_class: "IPM.Appointment".into(), subject: subj.into(), props: json!({"is_meeting": true, "start": "2027-01-04T09:00:00Z", "end": "2027-01-04T10:00:00Z"}), ..Default::default() }).await.unwrap();
    }
    s.create_item(
        a.id,
        sub.id,
        NewItem {
            item_class: "IPM.Note".into(),
            subject: "Memo".into(),
            props: json!({}),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(logged(&s, a.id).await.is_empty());
    s.delete_folder(a.id, sub.id).await.unwrap();
    let log = logged(&s, a.id).await;
    // Two copies of each meeting (before the delete, and the stamped version from the dumpster); a note is not logged.
    assert_eq!(log.iter().filter(|i| i.subject == "Standup").count(), 2);
    assert_eq!(log.iter().filter(|i| i.subject == "Offsite").count(), 2);
    assert_eq!(log.len(), 4);
    assert!(s.items(a.id, sub.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn deleting_a_folder_with_a_hold_copies_once_and_a_disabled_mailbox_not_at_all() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let cal = s.folder_by_role(a.id, FolderRole::Calendar).await.unwrap();
    let sub = s
        .create_folder(a.id, cal.id, "Team", "IPF.Appointment")
        .await
        .unwrap();
    s.create_item(
        a.id,
        sub.id,
        NewItem {
            item_class: "IPM.Appointment".into(),
            subject: "Standup".into(),
            props: json!({"is_meeting": true}),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    s.set_attr(
        a.id,
        ex_store::quota::attrs::SINGLE_ITEM_RECOVERY,
        "true",
        Source::Local,
    )
    .await
    .unwrap();
    s.delete_folder(a.id, sub.id).await.unwrap();
    assert_eq!(logged(&s, a.id).await.len(), 1);
    let sub = s
        .create_folder(a.id, cal.id, "Team2", "IPF.Appointment")
        .await
        .unwrap();
    s.create_item(
        a.id,
        sub.id,
        NewItem {
            item_class: "IPM.Appointment".into(),
            subject: "Other".into(),
            props: json!({"is_meeting": true}),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    s.set_attr(a.id, ATTR_DISABLED, "true", Source::Local)
        .await
        .unwrap();
    s.delete_folder(a.id, sub.id).await.unwrap();
    assert!(!logged(&s, a.id).await.iter().any(|i| i.subject == "Other"));
}

#[tokio::test]
async fn a_hold_stops_the_second_copy_of_a_hard_delete() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    s.set_attr(
        a.id,
        ex_store::quota::attrs::SINGLE_ITEM_RECOVERY,
        "true",
        Source::Local,
    )
    .await
    .unwrap();
    let m = meeting(&s, a.id, "Review", true).await;
    s.delete_item(a.id, m.id).await.unwrap();
    assert_eq!(logged(&s, a.id).await.len(), 1);
}

#[tokio::test]
async fn a_litigation_hold_stops_it_too() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    s.set_attr(
        a.id,
        ex_store::quota::attrs::LITIGATION_HOLD,
        "true",
        Source::Local,
    )
    .await
    .unwrap();
    let m = meeting(&s, a.id, "Review", true).await;
    s.delete_item(a.id, m.id).await.unwrap();
    assert_eq!(logged(&s, a.id).await.len(), 1);
}

#[tokio::test]
async fn the_calendar_logging_quota_stops_logging_and_updates_are_still_stamped() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    assert_eq!(
        s.calendar_logging_quota(a.id).await.unwrap().0,
        Some(6_442_450_944)
    );
    // Over the quota means larger than it: the first copy fits into an empty folder.
    s.set_attr(a.id, ATTR_QUOTA, "10", Source::Local)
        .await
        .unwrap();
    let m = meeting(&s, a.id, "Quota", true).await;
    let mut props = m.props.clone();
    for n in 0..4 {
        props["n"] = json!(n);
        s.update_props(a.id, m.id, &format!("Quota {n}"), &props)
            .await
            .unwrap();
    }
    assert_eq!(logged(&s, a.id).await.len(), 1);
    assert_eq!(version(&s, a.id, m.id).await, Some(5));
    // Group operations log nothing over the quota.
    let deleted = s
        .folder_by_role(a.id, FolderRole::DeletedItems)
        .await
        .unwrap();
    s.move_item(a.id, m.id, deleted.id).await.unwrap();
    assert_eq!(logged(&s, a.id).await.len(), 1);
    // `unlimited` is a fifth of RecoverableItemsQuota (30 GB by default).
    s.set_attr(a.id, ATTR_QUOTA, "unlimited", Source::Local)
        .await
        .unwrap();
    assert_eq!(
        s.calendar_logging_quota(a.id).await.unwrap().0,
        Some(32_212_254_720 / 5)
    );
}

#[tokio::test]
async fn a_mailbox_with_the_version_store_disabled_is_not_logged_and_its_log_expires_at_once() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let m = meeting(&s, a.id, "Off", true).await;
    s.update_props(a.id, m.id, "Off 1", &m.props).await.unwrap();
    assert_eq!(logged(&s, a.id).await.len(), 1);
    s.set_attr(a.id, ATTR_DISABLED, "true", Source::Local)
        .await
        .unwrap();
    s.update_props(a.id, m.id, "Off 2", &m.props).await.unwrap();
    assert_eq!(logged(&s, a.id).await.len(), 1);
    assert_eq!(s.purge_expired_calendar_logs(Utc::now()).await.unwrap(), 1);
    assert!(logged(&s, a.id).await.is_empty());
}

#[tokio::test]
async fn calendar_logging_expires_after_31_days() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let m = meeting(&s, a.id, "Old", true).await;
    s.update_props(a.id, m.id, "Old 1", &m.props).await.unwrap();
    assert_eq!(
        s.purge_expired_calendar_logs(Utc::now() + Duration::days(30))
            .await
            .unwrap(),
        0
    );
    assert_eq!(logged(&s, a.id).await.len(), 1);
    assert_eq!(
        s.purge_expired(Utc::now() + Duration::days(32))
            .await
            .unwrap()
            .purged,
        1
    );
    assert!(logged(&s, a.id).await.is_empty());
}

#[tokio::test]
async fn the_copies_are_outside_folder_counts_and_the_mailbox_size() {
    let (_d, s) = store().await;
    let a = s
        .create_account("bob@example.com", "Bob", None)
        .await
        .unwrap();
    let cal = s.folder_by_role(a.id, FolderRole::Calendar).await.unwrap();
    let m = meeting(&s, a.id, "Counts", true).await;
    let usage = s.usage(a.id).await.unwrap();
    let counts = s.folder_counts(a.id, cal.id).await.unwrap();
    s.update_props(a.id, m.id, "Counts", &json!({"is_meeting": true, "x": 1}))
        .await
        .unwrap();
    s.update_props(a.id, m.id, "Counts 2", &json!({"is_meeting": true, "x": 2}))
        .await
        .unwrap();
    let after = s.usage(a.id).await.unwrap();
    assert_eq!(
        (after.items, after.deleted_items),
        (usage.items, usage.deleted_items + 2)
    );
    assert_eq!(
        s.folder_counts(a.id, cal.id).await.unwrap().total,
        counts.total
    );
    assert_eq!(s.items(a.id, cal.id).await.unwrap().len(), 1);
    assert!(
        s.changes(a.id, cal.id, 0)
            .await
            .unwrap()
            .changed
            .iter()
            .all(|i| i.folder_id == cal.id)
    );
    // Not a dumpster item: nothing recoverable from Deletions.
    assert!(
        s.dumpster_items(a.id, ex_store::DumpsterFolder::Deletions)
            .await
            .unwrap()
            .is_empty()
    );
    // The copies belong to the recoverable size: the dumpster view reads the same rows.
    assert_eq!(logged(&s, a.id).await.len(), 2);
}
