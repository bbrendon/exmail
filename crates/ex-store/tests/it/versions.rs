//! Copy on write under a litigation hold: which changes of calendar entries, tasks and contacts make a version.

use ex_store::{DumpsterFolder, Flags, FolderRole, NewItem, Source, Store, quota::attrs};
use serde_json::{Value, json};

/// Creates an item in `role`, changes its properties to `after`, and returns how many versions there are then.
async fn versions_after(s: &Store, account: i64, role: FolderRole, class: &str, flags: Flags, before: Value, after: Value) -> usize {
    let folder = s.folder_by_role(account, role).await.unwrap();
    let item = s
        .create_item(account, folder.id, NewItem { item_class: class.into(), subject: "x".into(), props: before, flags, ..Default::default() })
        .await
        .unwrap();
    let count = async || s.dumpster_items(account, DumpsterFolder::Versions).await.unwrap().len();
    let had = count().await;
    s.update_props(account, item.id, "x", &after).await.unwrap();
    count().await - had
}

#[tokio::test]
async fn tracked_fields_of_calendar_entries_and_tasks_are_versioned() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).await.unwrap();
    let a = s.create_account("bob@example.com", "Bob", None).await.unwrap().id;
    let cal = json!({"start": "2027-01-04T09:00:00Z", "location": "Here", "reminder_minutes": 15, "busy": "busy", "attendees": [{"email": "a@example.com", "response": "none"}]});
    let with = |k: &str, v: Value| {
        let mut c = cal.clone();
        c[k] = v;
        c
    };
    let calendar = async |after| versions_after(&s, a, FolderRole::Calendar, "IPM.Appointment", Flags::default(), cal.clone(), after).await;
    assert_eq!(calendar(with("location", json!("There"))).await, 0, "no hold");
    s.set_attr(a, attrs::SINGLE_ITEM_RECOVERY, "true", Source::Local).await.unwrap();
    assert_eq!(calendar(with("location", json!("There"))).await, 0, "Single Item Recovery alone");
    s.set_attr(a, attrs::LITIGATION_HOLD, "true", Source::Local).await.unwrap();
    assert_eq!(calendar(with("location", json!("There"))).await, 1);
    assert_eq!(calendar(with("start", json!("2027-01-04T09:30:00Z"))).await, 1);
    assert_eq!(calendar(with("attendees", json!([{"email": "b@example.com", "response": "none"}]))).await, 1);
    assert_eq!(calendar(with("attendees", json!([{"email": "a@example.com", "response": "accept"}]))).await, 0);
    assert_eq!(calendar(with("reminder_minutes", json!(5))).await, 0);
    assert_eq!(calendar(with("busy", json!("free"))).await, 0);
    let task = json!({"due": "2027-01-05T00:00:00Z", "complete": false});
    let tasks = async |after| versions_after(&s, a, FolderRole::Tasks, "IPM.Task", Flags::default(), task.clone(), after).await;
    assert_eq!(tasks(json!({"due": "2027-01-06T00:00:00Z", "complete": false})).await, 1);
    assert_eq!(tasks(json!({"due": "2027-01-05T00:00:00Z", "complete": true})).await, 0);
    // Contacts are unsent messages in Exchange, so they are never versioned; nor is a draft.
    let change = (json!({"given_name": "A"}), json!({"given_name": "B", "body": {"text": "n"}}));
    assert_eq!(versions_after(&s, a, FolderRole::Contacts, "IPM.Contact", Flags::default(), change.0.clone(), change.1.clone()).await, 0);
    assert_eq!(versions_after(&s, a, FolderRole::Drafts, "IPM.Note", Flags::DRAFT, change.0, change.1).await, 0);
}
