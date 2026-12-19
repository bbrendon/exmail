//! The Birthday Assistant against a real temp-dir store: contacts and their items are the store's own rows,
//! and the assistant reconciles the Birthdays folder (`IPF.Appointment.Birthday`) the way Exchange's
//! `BirthdayAssistant` does.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, TimeZone, Utc};
use ex_assist::birthday;
use ex_pim::{BusyStatus, CalendarItem, Contact, RecurrencePattern, RecurrenceRange};
use ex_store::{Account, Flags, Folder, FolderRole, Item, NewItem, Store};
use serde_json::json;

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    account: Account,
    contacts: Folder,
    birthdays: Folder,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let account = store.create_account("alice@contoso.test", "Alice", None).await.unwrap();
    let contacts = store.folder_by_role(account.id, FolderRole::Contacts).await.unwrap();
    let root = store.folder_by_role(account.id, FolderRole::MsgFolderRoot).await.unwrap();
    let birthdays = store.create_folder(account.id, root.id, "Birthdays", "IPF.Appointment.Birthday").await.unwrap();
    Fixture { _dir: dir, store, account, contacts, birthdays }
}

fn birthday(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap()
}

impl Fixture {
    async fn add_contact(&self, contact: &Contact) -> Item {
        self.store
            .create_item(
                self.account.id,
                self.contacts.id,
                NewItem {
                    item_class: "IPM.Contact".into(),
                    subject: contact.display(),
                    props: contact.to_props(),
                    flags: Flags::default(),
                    keywords: Vec::new(),
                },
            )
            .await
            .unwrap()
    }

    async fn add_linked_contact(&self, contact: &Contact, person: [u8; 16]) -> Item {
        let mut props = contact.to_props();
        // PersonIdProperty.PersonIdToConversationIndex: 22 bytes, 1 at byte 0, the 16 PersonId bytes at 6.
        let mut index = [0u8; 22];
        index[0] = 1;
        index[6..].copy_from_slice(&person);
        props["ConversationIndex"] = json!(BASE64.encode(index));
        props["ConversationIndexTracking"] = json!(true);
        self.store
            .create_item(self.account.id, self.contacts.id, NewItem { item_class: "IPM.Contact".into(), subject: contact.display(), props, flags: Flags::default(), keywords: Vec::new() })
            .await
            .unwrap()
    }

    async fn events(&self) -> Vec<Item> {
        self.store.items(self.account.id, self.birthdays.id).await.unwrap()
    }

    async fn set_time_zone(&self, name: &str) {
        let root = self.store.folder_by_role(self.account.id, FolderRole::Root).await.unwrap();
        let key = format!("userconfig.{}.OWA.UserOptions", root.id);
        let cfg = json!({"dictionary": [{"key": {"type": "String", "values": ["timezone"]},
            "value": {"type": "String", "values": [name]}}], "xml": null, "binary": null, "rev": 1});
        self.store.set_config(self.account.id, &key, Some(&cfg)).await.unwrap();
    }
}

fn cal_of(item: &Item) -> CalendarItem {
    CalendarItem::from_props(&item.props)
}

fn contact(name: &str, when: Option<DateTime<Utc>>) -> Contact {
    Contact { display_name: name.into(), birthday: when, ..Contact::default() }
}

#[tokio::test]
async fn creates_the_yearly_all_day_event_and_its_reminder() {
    let fx = fixture().await;
    fx.add_contact(&contact("XPT Birthday", Some(birthday(1980, 5, 10)))).await;

    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();

    let events = fx.events().await;
    assert_eq!(events.len(), 1, "one event for the contact");
    let item = &events[0];
    assert_eq!(item.item_class, "IPM.Appointment");
    let c = cal_of(item);
    // ClientStrings.BirthdaySubject: "{0} birthday".
    assert_eq!(c.subject, "XPT Birthday birthday");
    assert!(c.all_day, "BirthdayBeforeStoreObjectSavedProxy.IsAllDayEvent = true");
    assert_eq!(c.busy, BusyStatus::Free, "BirthdayBeforeStoreObjectSavedProxy.FreeBusyStatus = Free");
    // CreateBirthdayEventForContact.DefaultMinutesBeforeStart = 1080.
    assert_eq!(c.reminder_minutes, Some(1080));
    // Default mailbox zone is UTC: local midnight of the birth day.
    assert_eq!(c.start, Some(Utc.with_ymd_and_hms(1980, 5, 10, 0, 0, 0).unwrap()));
    assert_eq!(c.end, Some(Utc.with_ymd_and_hms(1980, 5, 11, 0, 0, 0).unwrap()));
    assert_eq!(c.timezone.as_deref(), Some("UTC"));
    let recurrence = c.recurrence.expect("yearly series");
    assert_eq!(recurrence.pattern, RecurrencePattern::YearlyByDate { month: 5, day: 10 });
    assert_eq!(recurrence.range, RecurrenceRange::NoEnd);
    assert_eq!(recurrence.interval, 1);
    // The item carries the source contact marker.
    let contact_id = item_id_of_contact(&fx, "XPT Birthday").await.to_string();
    assert_eq!(item.props["BirthdayContactId"].as_str(), Some(contact_id.as_str()));
    assert_eq!(item.props["BirthdayContactAttributionDisplayName"].as_str(), Some("Outlook"));
    assert_eq!(item.props["IsBirthdayContactWritable"].as_bool(), Some(true));
    assert!(item.props["BirthdayPersonId"].as_str().is_some_and(|p| p.starts_with("item:")));
}

async fn item_id_of_contact(fx: &Fixture, name: &str) -> i64 {
    fx.store.items(fx.account.id, fx.contacts.id).await.unwrap().into_iter().find(|i| Contact::from_props(&i.props).display_name == name).unwrap().id
}

#[tokio::test]
async fn the_event_starts_at_local_midnight_in_the_mailbox_time_zone() {
    let fx = fixture().await;
    fx.set_time_zone("W. Europe Standard Time").await;
    fx.add_contact(&contact("Ann", Some(birthday(1980, 5, 10)))).await;

    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();

    let events = fx.events().await;
    assert_eq!(events.len(), 1);
    let c = cal_of(&events[0]);
    // May is CEST (UTC+2) in W. Europe Standard Time: local midnight is 22:00 UTC the day before
    // (BirthdayBeforeStoreObjectSavedProxy: `new ExDateTime(timeZone, year, month, day)`).
    assert_eq!(c.start, Some(Utc.with_ymd_and_hms(1980, 5, 9, 22, 0, 0).unwrap()));
    assert_eq!(c.end, Some(Utc.with_ymd_and_hms(1980, 5, 10, 22, 0, 0).unwrap()));
    assert_eq!(c.timezone.as_deref(), Some("W. Europe Standard Time"));
}

#[tokio::test]
async fn updates_the_event_in_place_and_is_idempotent() {
    let fx = fixture().await;
    let first = fx.add_contact(&contact("Ann", Some(birthday(1980, 5, 10)))).await;
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    let events = fx.events().await;
    assert_eq!(events.len(), 1);
    let event_id = events[0].id;

    // Running again changes nothing.
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    assert_eq!(fx.events().await.len(), 1);
    assert_eq!(fx.events().await[0].id, event_id);
    assert_eq!(fx.events().await[0].subject, "Ann birthday");

    // Rename and change the birthday: the same event item takes the new values
    // (UpdateBirthdayEventForContact.ShouldEventBeUpdated, then BeforeStoreObjectSaved re-sets the series).
    let mut c = Contact::from_props(&first.props);
    c.display_name = "Ann Lee".into();
    c.birthday = Some(birthday(1990, 6, 15));
    fx.store.update_props(fx.account.id, first.id, &c.display(), &c.to_props()).await.unwrap();
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();

    let events = fx.events().await;
    assert_eq!(events.len(), 1, "updated, not re-created");
    assert_eq!(events[0].id, event_id);
    let c = cal_of(&events[0]);
    assert_eq!(c.subject, "Ann Lee birthday");
    assert_eq!(c.start, Some(birthday(1990, 6, 15)));
    assert_eq!(c.end, Some(birthday(1990, 6, 16)));
    assert_eq!(c.recurrence.unwrap().pattern, RecurrencePattern::YearlyByDate { month: 6, day: 15 });
    // Update keeps the existing popup reminder settings (UpdateBirthdayEventForContact copies them).
    assert_eq!(c.reminder_minutes, Some(1080));
}

#[tokio::test]
async fn clearing_the_birthday_or_deleting_the_contact_removes_the_event() {
    let fx = fixture().await;
    let item = fx.add_contact(&contact("Ann", Some(birthday(1980, 5, 10)))).await;
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    assert_eq!(fx.events().await.len(), 1);

    // Birthday cleared (ObjectModified with BirthdayPropertyChanged): no event any more.
    let mut c = Contact::from_props(&item.props);
    c.birthday = None;
    fx.store.update_props(fx.account.id, item.id, &c.display(), &c.to_props()).await.unwrap();
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    assert!(fx.events().await.is_empty(), "cleared birthday removes the event");

    // Birthday back, then the contact deleted: the event goes with it.
    let mut c = Contact::from_props(&fx.store.item(fx.account.id, item.id).await.unwrap().props);
    c.birthday = Some(birthday(1980, 5, 10));
    fx.store.update_props(fx.account.id, item.id, &c.display(), &c.to_props()).await.unwrap();
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    assert_eq!(fx.events().await.len(), 1);

    fx.store.delete_item(fx.account.id, item.id).await.unwrap();
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    assert!(fx.events().await.is_empty(), "deleted contact removes the event");
}

#[tokio::test]
async fn no_event_without_a_birthday_or_the_birthdays_folder() {
    let fx = fixture().await;
    fx.add_contact(&contact("No Birthday", None)).await;
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    assert!(fx.events().await.is_empty());

    // A mailbox without the Birthdays folder (before OWA's first run) gets no events; when the folder
    // appears the next reconciliation fills it (the assistant wakes on the hierarchy change).
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let account = store.create_account("bob@contoso.test", "Bob", None).await.unwrap();
    let contacts = store.folder_by_role(account.id, FolderRole::Contacts).await.unwrap();
    let c = contact("Bob", Some(birthday(1970, 1, 2)));
    store
        .create_item(account.id, contacts.id, NewItem { item_class: "IPM.Contact".into(), subject: c.display(), props: c.to_props(), flags: Flags::default(), keywords: Vec::new() })
        .await
        .unwrap();
    birthday::sync_account(&store, account.id).await.unwrap();
    assert!(store.folders(account.id).await.unwrap().iter().all(|f| f.folder_class != "IPF.Appointment.Birthday"));
    let root = store.folder_by_role(account.id, FolderRole::MsgFolderRoot).await.unwrap();
    let birthdays = store.create_folder(account.id, root.id, "Birthdays", "IPF.Appointment.Birthday").await.unwrap();
    birthday::sync_account(&store, account.id).await.unwrap();
    let events = store.items(account.id, birthdays.id).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(cal_of(&events[0]).subject, "Bob birthday");
}

#[tokio::test]
async fn a_hidden_contact_gets_no_event() {
    let fx = fixture().await;
    let c = contact("Hidden", Some(birthday(1980, 5, 10)));
    let mut props = c.to_props();
    // ContactSchema.NotInBirthdayCalendar (PidLidNotInBirthdayCalendar): "remove this birthday from the calendar".
    props["NotInBirthdayCalendar"] = json!(true);
    fx.store
        .create_item(fx.account.id, fx.contacts.id, NewItem { item_class: "IPM.Contact".into(), subject: c.display(), props, flags: Flags::default(), keywords: Vec::new() })
        .await
        .unwrap();
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    assert!(fx.events().await.is_empty());
}

#[tokio::test]
async fn linked_contacts_share_one_event_and_the_survivor_takes_it_over() {
    let fx = fixture().await;
    let person = [7u8; 16];
    let first = fx.add_linked_contact(&contact("Ann", Some(birthday(1980, 5, 10))), person).await;
    // Same month and day, different year: BirthdayContactGroupingProvider groups by "month day" only.
    let second = fx.add_linked_contact(&contact("Ann (work)", Some(birthday(1981, 5, 10))), person).await;

    // BirthdayContactGroupingProvider/UpdateBirthdaysForLinkedContacts: one event per person and date, the
    // first contact in attribution/creation order represents it.
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    let events = fx.events().await;
    assert_eq!(events.len(), 1, "duplicates share one event");
    let first_id = first.id.to_string();
    assert_eq!(events[0].props["BirthdayContactId"].as_str(), Some(first_id.as_str()));
    assert_eq!(cal_of(&events[0]).start, Some(birthday(1980, 5, 10)), "the representative's year wins");
    let event_id = events[0].id;

    // The representing contact is deleted: the other linked contact takes over the same event
    // (FindUnclaimedBirthdayEventsForPersonId).
    fx.store.delete_item(fx.account.id, first.id).await.unwrap();
    birthday::sync_account(&fx.store, fx.account.id).await.unwrap();
    let events = fx.events().await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, event_id, "the event is re-pointed, not re-created");
    let second_id = second.id.to_string();
    assert_eq!(events[0].props["BirthdayContactId"].as_str(), Some(second_id.as_str()));
    assert_eq!(cal_of(&events[0]).subject, "Ann (work) birthday");
    assert_eq!(cal_of(&events[0]).start, Some(birthday(1981, 5, 10)));
}
