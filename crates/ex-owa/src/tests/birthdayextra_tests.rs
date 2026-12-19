//! `EnableBirthdayCalendar`, `DisableBirthdayCalendar` and `CreateBirthdayEvent` (`calactions.rs`).

use super::calactions_tests::seed_birthday;
use super::mailactions_tests::{account, hdr};
use super::*;
use ex_store::FolderRole;

/// `DisableBirthdayCalendar` hides the Birthdays folder and `EnableBirthdayCalendar` brings it back with its calendar entry.
#[tokio::test]
async fn birthday_calendar_can_be_disabled_and_enabled() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let acct = account(&e, "alice@example.test").await;
    let _seed = seed_birthday(&e).await;
    let hidden = || async { e.state.store.folders_all(acct.id).await.unwrap().into_iter().find(|f| f.folder_class == "IPF.Appointment.Birthday").unwrap().hidden };
    let r = service(&e, &alice, &canary, "DisableBirthdayCalendar", &json!({})).await;
    assert_eq!(r.json()["WasSuccessful"], true, "{}", r.body);
    assert!(hidden().await);
    let r = service(&e, &alice, &canary, "EnableBirthdayCalendar", &json!({})).await;
    let b = r.json();
    assert_eq!(b["WasSuccessful"], true, "{}", r.body);
    assert!(b["NewFolderId"]["Id"].as_str().is_some_and(|s| !s.is_empty()), "{}", r.body);
    assert!(b["NewCalendarEntryId"]["Id"].as_str().is_some_and(|s| !s.is_empty()), "{}", r.body);
    assert!(!hidden().await);
}

/// `CreateBirthdayEvent` makes the contact and its event; a request without a name part is the argument fault.
#[tokio::test]
async fn create_birthday_event_makes_a_contact_and_its_event() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let _seed = seed_birthday(&e).await;
    let r = service(
        &e,
        &alice,
        &canary,
        "CreateBirthdayEvent",
        &json!({"Header": hdr(), "Body": {"__type": "CreateBirthdayEventRequest:#Exchange", "Birthday": "1990-06-15T00:00:00",
            "GivenName": "Zed", "Surname": "Zimmer", "PopupReminderSettings": [{"IsReminderSet": true, "ReminderMinutesBeforeStart": 60}]}}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ev = &r.json()["Body"]["BirthdayEvent"];
    assert_eq!(ev["Name"], "Zed Zimmer birthday", "{}", r.body);
    assert_eq!(ev["IsWritable"], true, "{}", r.body);
    assert_eq!(ev["PopupReminderSettings"][0]["ReminderMinutesBeforeStart"], 60, "{}", r.body);
    let acct = account(&e, "alice@example.test").await;
    let contacts = e.state.store.folder_by_role(acct.id, FolderRole::Contacts).await.unwrap();
    assert!(e.state.store.items(acct.id, contacts.id).await.unwrap().iter().any(|c| c.subject == "Zed Zimmer"));
    let r = service(&e, &alice, &canary, "CreateBirthdayEvent", &json!({"Header": hdr(), "Body": {"Birthday": "1990-06-15T00:00:00"}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}
