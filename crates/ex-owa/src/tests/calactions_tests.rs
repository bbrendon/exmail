//! The calendar actions that are no EWS operation (`calactions.rs`) and the appointment shapes of `GetItem` / `GetCalendarEvent`
//! (`calitem.rs`), with requests as the OWA client sends them.

use super::*;

const HDR: &str = r#"{"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"}"#;

fn hdr() -> Value {
    serde_json::from_str(HDR).unwrap()
}

async fn create_appointment(e: &Env, cookies: &str, canary: &str, extra: Value) -> (String, String) {
    let now = chrono::Utc::now();
    let at = |h: i64| (now + chrono::Duration::hours(h)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut item = json!({"__type": "CalendarItem:#Exchange", "Subject": "Standup", "Start": at(30), "End": at(31), "Location": "Room 1",
        "ReminderIsSet": true, "ReminderMinutesBeforeStart": 15});
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        item[k] = v;
    }
    let r = service(e, cookies, canary, "CreateItem", &json!({"Header": hdr(), "Body": {"MessageDisposition": "SaveOnly", "SendMeetingInvitations": "SendToNone", "Items": [item]}})).await;
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseCode"], "NoError", "{}", r.body);
    let id = &m["Items"][0]["ItemId"];
    (id["Id"].as_str().unwrap().to_owned(), id["ChangeKey"].as_str().unwrap().to_owned())
}

async fn reminders(e: &Env, cookies: &str, canary: &str) -> Vec<Value> {
    let r = service(e, cookies, canary, "GetReminders", &json!({"Header": hdr(), "Body": {"__type": "GetRemindersRequest:#Exchange",
        "EndTime": (chrono::Utc::now() + chrono::Duration::days(10)).format("%Y-%m-%dT%H:%M:%S").to_string(), "MaxItems": 0}})).await;
    r.json()["Body"]["Reminders"].as_array().cloned().unwrap()
}

/// `GetCalendarEvent` answers the event of an id as an `ItemInfoResponseMessage` with the body.
#[tokio::test]
async fn get_calendar_event_answers_the_event() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let (id, _) = create_appointment(&e, &alice, &canary, json!({"Body": {"BodyType": "Text", "Value": "Agenda"}})).await;
    let r = service(&e, &alice, &canary, "GetCalendarEvent", &json!({"Header": hdr(), "Body": {"__type": "GetCalendarEventRequest:#Exchange", "EventIds": [{"__type": "ItemId:#Exchange", "Id": id}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let item = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(item["ResponseCode"], "NoError", "{}", r.body);
    let ev = &item["Items"][0];
    assert_eq!(ev["Subject"], "Standup", "{ev}");
    assert!(ev["Body"]["Value"].as_str().is_some_and(|b| b.contains("Agenda")), "{ev}");
    // The extended properties of the request's shape come back: the client makes a forward's subject from 0x0E1D.
    let shape = json!({"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly",
        "AdditionalProperties": [{"__type": "ExtendedPropertyUri:#Exchange", "PropertyTag": "0xe1d", "PropertyType": "String"}]});
    let r = service(&e, &alice, &canary, "GetCalendarEvent", &json!({"Header": hdr(), "Body": {"__type": "GetCalendarEventRequest:#Exchange", "ItemShape": shape, "EventIds": [{"__type": "ItemId:#Exchange", "Id": id}]}})).await;
    let ext = &r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["ExtendedProperty"];
    assert_eq!((&ext[0]["ExtendedFieldURI"]["PropertyTag"], &ext[0]["Value"]), (&json!("0xe1d"), &json!("Standup")), "{}", r.body);
    // No id: the lab's fault.
    let r = service(&e, &alice, &canary, "GetCalendarEvent", &json!({"Header": hdr(), "Body": {"__type": "GetCalendarEventRequest:#Exchange", "EventIds": []}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

/// `GetItem` with `FullCalendarItem` carries the members of the OWA schema: wall clocks, state, reminders as numbers.
#[tokio::test]
async fn get_item_full_calendar_item_has_the_owa_members() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let (id, _) = create_appointment(&e, &alice, &canary, json!({})).await;
    let r = service(&e, &alice, &canary, "GetItem", &json!({"Header": hdr(), "Body": {"__type": "GetItemRequest:#Exchange", "ShapeName": "FullCalendarItem",
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": id}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let it = &r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0];
    for k in ["StartWallClock", "EndWallClock", "AppointmentState", "ResponseType", "IsOrganizer", "ConversationId", "Body"] {
        assert!(!it[k].is_null(), "{k} missing: {it}");
    }
    assert_eq!(it["ReminderMinutesBeforeStart"], 15, "{it}");
    assert!(it["FreeBusyType"].is_string() && it["LegacyFreeBusyStatus"].is_null(), "{it}");
}

/// `PerformReminderAction`: dismissing the reminder of an appointment takes it off `GetReminders`; snoozing moves its time.
#[tokio::test]
async fn perform_reminder_action_dismisses_and_snoozes() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let (a, a_key) = create_appointment(&e, &alice, &canary, json!({"Subject": "Dismiss me"})).await;
    let (b, b_key) = create_appointment(&e, &alice, &canary, json!({"Subject": "Snooze me"})).await;
    assert_eq!(reminders(&e, &alice, &canary).await.len(), 2);
    let act = |kind: i64, id: &str, key: &str, time: Option<&str>| {
        let mut a = json!({"__type": "ReminderItemAction:#Exchange", "ActionType": kind, "ItemId": {"__type": "ItemId:#Exchange", "Id": id, "ChangeKey": key}});
        if let Some(t) = time {
            a["NewReminderTime"] = json!(t);
        }
        a
    };
    let new_time = (chrono::Utc::now() + chrono::Duration::days(3)).format("%Y-%m-%dT%H:%M:%S").to_string();
    let r = service(&e, &alice, &canary, "PerformReminderAction", &json!({"Header": hdr(), "Body": {"__type": "PerformReminderActionRequest:#Exchange",
        "ReminderItemActions": [act(0, &a, &a_key, None), act(1, &b, &b_key, Some(&new_time))]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ids = r.json()["Body"]["ItemIds"].as_array().cloned().unwrap();
    assert_eq!(ids.len(), 2, "{}", r.body);
    assert_ne!(ids[0]["ChangeKey"], json!(a_key), "the item was saved: {}", r.body);
    let rem = reminders(&e, &alice, &canary).await;
    assert_eq!(rem.len(), 1, "{rem:?}");
    assert_eq!(rem[0]["Subject"], "Snooze me");
    // The new time has no offset: Exchange parses it in the item's StartTimeZone (`ParseTimeZoneRelated`); an item
    // without one runs in the mailbox session's zone (here the server's).
    use chrono::TimeZone;
    let naive = chrono::NaiveDateTime::parse_from_str(&new_time, "%Y-%m-%dT%H:%M:%S").unwrap();
    let want = chrono::Local.from_local_datetime(&naive).single().unwrap().with_timezone(&chrono::Utc);
    assert_eq!(rem[0]["ReminderTime"], json!(want.format("%Y-%m-%dT%H:%M:%SZ").to_string()), "{}", rem[0]);
    // An action without a change key is skipped, none at all is the lab's internal error.
    let r = service(&e, &alice, &canary, "PerformReminderAction", &json!({"Header": hdr(), "Body": {"__type": "PerformReminderActionRequest:#Exchange",
        "ReminderItemActions": [act(0, &b, "", None)]}})).await;
    assert_eq!(r.json()["Body"]["ItemIds"], json!([]), "{}", r.body);
    let r = service(&e, &alice, &canary, "PerformReminderAction", &json!({"Header": hdr(), "Body": {"__type": "PerformReminderActionRequest:#Exchange", "ReminderItemActions": []}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

/// A task's reminder row: Exchange's `AddSingleReminder` reads the calendar instance start/end, which a task has not, so
/// both are `ExDateTime.MinValue`; the group is `Task` (1) and the UID falls back to the item id (`ReminderType.UID`).
#[tokio::test]
async fn task_reminder_has_the_min_value_dates_and_group() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let due = (chrono::Utc::now() + chrono::Duration::days(2)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let r = service(&e, &alice, &canary, "CreateItem", &json!({"Header": hdr(), "Body": {"__type": "CreateItemRequest:#Exchange",
        "MessageDisposition": "SaveOnly", "Items": [{"__type": "Task:#Exchange", "Subject": "Remind me", "Status": "NotStarted",
            "DueDate": due, "ReminderIsSet": true, "ReminderDueBy": due}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["ResponseCode"], "NoError", "{}", r.body);
    let rows = reminders(&e, &alice, &canary).await;
    let t = rows.iter().find(|r| r["Subject"] == "Remind me").expect("task reminder");
    assert_eq!(t["ReminderGroupTypes"], 2, "{t}");
    assert_eq!(t["ReminderGroup"], 1, "{t}");
    assert_eq!(t["StartDate"], "0001-01-02T00:00:00Z", "{t}");
    assert_eq!(t["EndDate"], "0001-01-02T00:00:00Z", "{t}");
    assert!(t["UID"].as_str().is_some_and(|u| !u.is_empty()), "{t}");
}

/// The sharing queries, the birthday and holiday calendars and the feeds answer the lab's shapes.
#[tokio::test]
async fn calendar_sharing_birthday_and_holiday_answers() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let (id, key) = create_appointment(&e, &alice, &canary, json!({})).await;
    let _ = (id, key);
    let r = service(&e, &alice, &canary, "GetCalendarSharingRecipientInfo", &json!({"request": {"EmailAddresses": ["alice@example.test", "someone@gmail.com"]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = r.json();
    assert_eq!(v["Recipients"][0]["IsInsideOrganization"], true, "{v}");
    assert_eq!(v["Recipients"][0]["EmailAddress"]["MailboxType"], "Mailbox", "{v}");
    assert_eq!(v["Recipients"][1]["IsInsideOrganization"], false, "{v}");
    assert_eq!(v["Recipients"][1]["EmailAddress"]["MailboxType"], "Unknown", "{v}");
    let r = service(&e, &alice, &canary, "GetCalendarSharingRecipientInfo", &json!({"request": {"EmailAddresses": ["notanaddress"]}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    let r = service(&e, &alice, &canary, "GetBirthdayCalendarView", &json!({"Header": hdr(), "Body": {"__type": "GetBirthdayCalendarViewRequest:#Exchange",
        "StartRange": "2027-02-28T00:00:00.001", "EndRange": "2027-04-11T00:00:00.000"}})).await;
    assert_eq!(r.json()["Body"]["BirthdayEvents"], json!([]), "{}", r.body);
    let r = service(&e, &alice, &canary, "GetHolidayCalendars", &json!({"Header": hdr(), "Body": {"__type": "GetHolidayCalendarsRequest:#Exchange"}})).await;
    let n = r.json()["Body"]["AvailableCalendars"].as_array().map_or(0, Vec::len);
    assert_eq!(n, 116, "{}", r.body);
    // The feeds service is unreachable; both commands answer the CoreResources text, with their own response codes.
    let r = service(&e, &alice, &canary, "GetCalendarFeeds", &json!({"Header": hdr(), "Body": {"__type": "GetCalendarFeedsRequest:#Exchange", "PageId": 0}})).await;
    assert_eq!((r.json()["Body"]["ResponseCode"].clone(), r.json()["Body"]["MessageText"].clone()),
        (json!("ErrorCalendarFeedsUnavailable"), json!("Unable to process calendars feeds request.")), "{}", r.body);
    let r = service(&e, &alice, &canary, "GetCalendarFeedsLanguagesAndRegions", &json!({"Header": hdr(), "Body": {"__type": "GetCalendarFeedsLanguagesAndRegionsRequest:#Exchange"}})).await;
    assert_eq!((r.json()["Body"]["ResponseCode"].clone(), r.json()["Body"]["MessageText"].clone()),
        (json!("ErrorCalendarFeedsLanguagesAndRegionsUnavailable"), json!("Unable to process calendars feeds request.")), "{}", r.body);
}

// --------------------------------------------------------------------------------------- Birthday Assistant wiring

pub(super) struct BirthdaySeed {
    /// EWS id of the birthday event (the master).
    event_id: String,
    contact_id: i64,
    /// The contact's birthday, a couple of days from now so its reminder is inside the reminder pane's window.
    date: chrono::NaiveDate,
}

/// Seeds the Birthdays calendar, one contact with a birthday near now and lets the assistant create the event, the way
/// a client's first calendar load and a contact save do.
pub(super) async fn seed_birthday(e: &Env) -> BirthdaySeed {
    use ex_store::{FolderRole, NewItem};
    let store = &e.state.store;
    let acct = store.account_by_address("alice@example.test").await.unwrap().expect("alice");
    let mut date = chrono::Utc::now().date_naive() + chrono::Duration::days(2);
    // The assistant's recurrence start cannot be Feb 29 of a common year (it falls back to the 1st): keep the date usable.
    if date.format("%m-%d").to_string() == "02-29" {
        date += chrono::Duration::days(1);
    }
    let folders = store.folders(acct.id).await.unwrap();
    if !folders.iter().any(|f| f.folder_class == "IPF.Appointment.Birthday") {
        let root = store.folder_by_role(acct.id, FolderRole::MsgFolderRoot).await.unwrap();
        store.create_folder(acct.id, root.id, "Birthdays", "IPF.Appointment.Birthday").await.unwrap();
    }
    let contacts = store.folder_by_role(acct.id, FolderRole::Contacts).await.unwrap();
    let contact = ex_pim::Contact {
        display_name: "Birthday Person".into(),
        file_as: "Birthday Person".into(),
        birthday: Some(date.and_hms_opt(0, 0, 0).unwrap().and_utc()),
        ..Default::default()
    };
    let item = store
        .create_item(
            acct.id,
            contacts.id,
            NewItem { item_class: "IPM.Contact".into(), subject: "Birthday Person".into(), props: contact.to_props(), flags: ex_store::Flags(0), keywords: Vec::new() },
        )
        .await
        .unwrap();
    ex_assist::birthday::sync_account(store, acct.id).await.unwrap();
    let folder = store.folders(acct.id).await.unwrap().into_iter().find(|f| f.folder_class == "IPF.Appointment.Birthday").unwrap();
    let event = store
        .items(acct.id, folder.id)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.props.get("BirthdayContactId").is_some())
        .expect("the assistant created the birthday event");
    BirthdaySeed { event_id: ex_ews::EwsIds::new(&acct).item_of(&event), contact_id: item.id, date }
}

fn day_range(date: chrono::NaiveDate) -> (String, String) {
    use chrono::Datelike as _;
    let start = chrono::NaiveDate::from_ymd_opt(date.year(), date.month(), date.day()).unwrap() - chrono::Duration::days(1);
    let end = start + chrono::Duration::days(4);
    (format!("{}T00:00:00", start.format("%Y-%m-%d")), format!("{}T00:00:00", end.format("%Y-%m-%d")))
}

async fn birthday_events(e: &Env, cookies: &str, canary: &str, date: chrono::NaiveDate) -> Vec<Value> {
    let (start, end) = day_range(date);
    let r = service(e, cookies, canary, "GetBirthdayCalendarView", &json!({"Header": hdr(), "Body": {"__type": "GetBirthdayCalendarViewRequest:#Exchange",
        "StartRange": start, "EndRange": end}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    r.json()["Body"]["BirthdayEvents"].as_array().cloned().unwrap_or_default()
}

/// `GetBirthdayCalendarView` answers the assistant's event: `BirthdayEventConverter`'s members, the source contact and
/// person ids, the popup reminder the assistant gave it (`CreateBirthdayEventForContact`: 1080 minutes) and its id.
#[tokio::test]
async fn birthday_calendar_view_lists_the_assistant_events() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let seed = seed_birthday(&e).await;
    let events = birthday_events(&e, &alice, &canary, seed.date).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let ev = &events[0];
    assert_eq!(ev["Name"], "Birthday Person birthday", "{ev}");
    assert_eq!(ev["Attribution"], "Outlook", "{ev}");
    assert_eq!(ev["IsWritable"], true, "{ev}");
    assert_eq!(ev["Birthday"], format!("{}T00:00:00Z", seed.date.format("%Y-%m-%d")), "{ev}");
    assert!(ev["Id"]["Id"].as_str().is_some_and(|s| !s.is_empty()), "{ev}");
    assert!(ev["ContactId"]["Id"].as_str().is_some_and(|s| !s.is_empty()), "{ev}");
    assert!(ev["PersonId"]["Id"].as_str().is_some_and(|s| !s.is_empty()), "{ev}");
    assert_eq!(ev["PopupReminderSettings"][0]["IsReminderSet"], true, "{ev}");
    assert_eq!(ev["PopupReminderSettings"][0]["ReminderMinutesBeforeStart"], 1080, "{ev}");
    // A range that does not touch the birthday has no rows, and a start after the end is the request fault.
    let r = service(&e, &alice, &canary, "GetBirthdayCalendarView", &json!({"Header": hdr(), "Body": {"__type": "GetBirthdayCalendarViewRequest:#Exchange",
        "StartRange": "2001-01-01T00:00:00", "EndRange": "2001-01-02T00:00:00"}})).await;
    assert_eq!(r.json()["Body"]["BirthdayEvents"], json!([]), "{}", r.body);
    let r = service(&e, &alice, &canary, "GetBirthdayCalendarView", &json!({"Header": hdr(), "Body": {"__type": "GetBirthdayCalendarViewRequest:#Exchange",
        "StartRange": "2027-04-11T00:00:00", "EndRange": "2027-04-10T00:00:00"}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

/// The reminder of a birthday event is a Calendar reminder with the Birthdays group OR-ed in (1 | 4 = 5), and it names
/// its recurring series (`GetRemindersInternal.ReminderMatchesRequest` / `AddSingleReminder`).
#[tokio::test]
async fn birthday_reminder_has_the_birthday_group() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let _seed = seed_birthday(&e).await;
    let rem = reminders(&e, &alice, &canary).await;
    let row = rem.iter().find(|r| r["Subject"] == "Birthday Person birthday").expect("birthday reminder");
    assert_eq!(row["ReminderGroupTypes"], 5, "{row}");
    assert!(row["RecurringMasterItemId"].is_object(), "{row}");
    // A normal appointment of the calendar is still group Calendar (1).
    let (_, _) = create_appointment(&e, &alice, &canary, json!({"Subject": "Plain"})).await;
    let rem = reminders(&e, &alice, &canary).await;
    assert_eq!(rem.iter().find(|r| r["Subject"] == "Plain").unwrap()["ReminderGroupTypes"], 1, "{rem:?}");
}

/// `RemoveBirthdayEvent` sets `NotInBirthdayCalendar` on the source contact; the assistant then hard-deletes the event.
#[tokio::test]
async fn remove_birthday_event_hides_the_contact_birthday() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let seed = seed_birthday(&e).await;
    let r = service(&e, &alice, &canary, "RemoveBirthdayEvent", &json!({"contactId": {"__type": "ItemId:#Exchange", "Id": seed.event_id}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = r.json();
    assert_eq!((v["WasSuccessful"].clone(), v["ErrorCode"].clone()), (json!(true), json!(0)), "{v}");
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let contact = e.state.store.item(acct.id, seed.contact_id).await.unwrap();
    assert_eq!(contact.props["NotInBirthdayCalendar"], true, "{}", contact.props);
    // The assistant removes the event on the contact's change.
    ex_assist::birthday::sync_account(&e.state.store, acct.id).await.unwrap();
    assert!(birthday_events(&e, &alice, &canary, seed.date).await.is_empty());
    // An unknown event id is the service fault.
    let r = service(&e, &alice, &canary, "RemoveBirthdayEvent", &json!({"contactId": {"__type": "ItemId:#Exchange", "Id": seed.event_id}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
}

/// `UpdateBirthdayEvent` saves the popup reminder on the event and (when given) the birthday on the contact; the
/// assistant keeps the user's reminder on its next pass and moves the event to the new date.
#[tokio::test]
async fn update_birthday_event_keeps_the_edited_reminder() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let seed = seed_birthday(&e).await;
    let mut new_date = seed.date + chrono::Duration::days(1);
    if new_date.format("%m-%d").to_string() == "02-29" {
        new_date += chrono::Duration::days(1);
    }
    let birthday = format!("1985-{}T00:00:00", new_date.format("%m-%d"));
    let r = service(&e, &alice, &canary, "UpdateBirthdayEvent", &json!({"Header": hdr(), "Body": {"__type": "UpdateBirthdayEventRequest:#Exchange",
        "Id": {"__type": "ItemId:#Exchange", "Id": seed.event_id}, "Birthday": birthday,
        "PopupReminderSettings": [{"IsReminderSet": true, "ReminderMinutesBeforeStart": 60}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let ev = &r.json()["Body"]["BirthdayEvent"];
    assert_eq!(ev["Name"], "Birthday Person birthday", "{ev}");
    assert_eq!(ev["PopupReminderSettings"][0]["IsReminderSet"], true, "{ev}");
    assert_eq!(ev["PopupReminderSettings"][0]["ReminderMinutesBeforeStart"], 60, "{ev}");
    assert!(ev["ContactId"]["Id"].as_str().is_some_and(|s| !s.is_empty()), "{ev}");
    // The contact's birthday is written (midnight UTC, `NormalizeBirthdayForLocalPersistence`).
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let contact = e.state.store.item(acct.id, seed.contact_id).await.unwrap();
    assert_eq!(contact.props["birthday"], format!("1985-{}T00:00:00Z", new_date.format("%m-%d")), "{}", contact.props);
    // A later assistant pass keeps the edited reminder on the moved event.
    ex_assist::birthday::sync_account(&e.state.store, acct.id).await.unwrap();
    let events = birthday_events(&e, &alice, &canary, new_date).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["PopupReminderSettings"][0]["ReminderMinutesBeforeStart"], 60, "{events:?}");
    assert_eq!(events[0]["PopupReminderSettings"][0]["IsReminderSet"], true, "{events:?}");
    // Clearing the reminder is preserved too.
    let r = service(&e, &alice, &canary, "UpdateBirthdayEvent", &json!({"Header": hdr(), "Body": {"__type": "UpdateBirthdayEventRequest:#Exchange",
        "Id": {"__type": "ItemId:#Exchange", "Id": events[0]["Id"]["Id"]}, "PopupReminderSettings": [{"IsReminderSet": false}]}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    ex_assist::birthday::sync_account(&e.state.store, acct.id).await.unwrap();
    let events = birthday_events(&e, &alice, &canary, new_date).await;
    assert_eq!(events[0]["PopupReminderSettings"][0]["IsReminderSet"], false, "{events:?}");
}

/// `GetBirthdayEvent` answers the `BirthdayEvent` of one event of the Birthdays calendar, the missing-item error otherwise.
#[tokio::test]
async fn get_birthday_event_reads_one_event() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let seed = seed_birthday(&e).await;
    let r = service(&e, &alice, &canary, "GetBirthdayEvent", &json!({"__type": "GetBirthdayEventRequest:#Exchange", "CalendarItemId": {"__type": "ItemId:#Exchange", "Id": seed.event_id}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let b = r.json()["Body"].clone();
    assert_eq!((b["ResponseClass"].clone(), b["ResponseCode"].clone()), (json!("Success"), json!("NoError")), "{b}");
    assert_eq!(b["BirthdayEvent"]["Id"]["Id"], json!(seed.event_id), "{b}");
    assert!(b["BirthdayEvent"]["PopupReminderSettings"][0]["Id"].is_string(), "{b}");
    // The id of the contact is no birthday event.
    let ids = ex_ews::EwsIds::new(&e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap());
    let r = service(&e, &alice, &canary, "GetBirthdayEvent", &json!({"CalendarItemId": {"Id": ids.item(seed.contact_id)}})).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorItemNotFound", "{}", r.body);
    let r = service(&e, &alice, &canary, "GetBirthdayEvent", &json!({})).await;
    assert_eq!(r.json()["Body"]["ResponseClass"], "Error", "{}", r.body);
}
