//! The Recipient Cache population assistant against a real temp-dir store: the candidates come from the
//! mailbox's own messages, calendar and contacts plus the directory snapshot, and the hidden Recipient Cache
//! folder is reconciled the way Exchange's `RecipientCachePopulator` does.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, TimeZone, Utc};
use ex_assist::people::{self, DirectoryIndex, Stats};
use ex_directory::Directory;
use ex_pim::{Attendee, AttendeeKind, CalendarItem, Contact, ResponseStatus};
use ex_store::{Account, Flags, Folder, FolderRole, Item, NewItem, Source, Store, attrs};
use serde_json::{Value, json};

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    alice: Account,
    inbox: Folder,
    sent: Folder,
    calendar: Folder,
    contacts: Folder,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let alice = store.create_account("alice@contoso.test", "Alice", None).await.unwrap();
    let inbox = store.folder_by_role(alice.id, FolderRole::Inbox).await.unwrap();
    let sent = store.folder_by_role(alice.id, FolderRole::SentItems).await.unwrap();
    let calendar = store.folder_by_role(alice.id, FolderRole::Calendar).await.unwrap();
    let contacts = store.folder_by_role(alice.id, FolderRole::Contacts).await.unwrap();
    Fixture { _dir: dir, store, alice, inbox, sent, calendar, contacts }
}

impl Fixture {
    /// A fresh directory snapshot, as the assistant builds one for each pass.
    async fn index(&self) -> DirectoryIndex {
        let snapshot = Directory::new(self.store.clone()).snapshot().await.unwrap();
        DirectoryIndex::new(&snapshot)
    }

    async fn run(&self) -> Stats {
        let index = self.index().await;
        people::populate_recipient_cache(&self.store, &index, self.alice.id).await.unwrap()
    }

    async fn message(&self, folder: &Folder, from: &str, to: &str, at: DateTime<Utc>) -> Item {
        let raw = format!("From: {from}\r\nTo: {to}\r\nSubject: test\r\n\r\nbody\r\n");
        self.store.append_message(self.alice.id, folder.id, raw.as_bytes(), Flags::default(), &[], Some(at)).await.unwrap()
    }

    async fn add_contact(&self, folder: &Folder, contact: &Contact) -> Item {
        self.store
            .create_item(
                self.alice.id,
                folder.id,
                NewItem { item_class: "IPM.Contact".into(), subject: contact.display(), props: contact.to_props(), flags: Flags::default(), keywords: Vec::new() },
            )
            .await
            .unwrap()
    }

    async fn rc_folder(&self) -> Folder {
        self.store.special_folder(self.alice.id, "recipientcache").await.unwrap()
    }

    async fn rc_items(&self) -> Vec<Item> {
        let folder = self.rc_folder().await;
        self.store.items(self.alice.id, folder.id).await.unwrap()
    }

    async fn entry(&self, address: &str) -> Option<Item> {
        self.rc_items().await.into_iter().find(|item| email_of(&item.props).is_some_and(|e| e.eq_ignore_ascii_case(address)))
    }
}

fn email_of(props: &Value) -> Option<&str> {
    props.get("emails")?.get("EmailAddress1")?.as_str()
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap()
}

fn address(email: &str) -> Contact {
    let mut contact = Contact::default();
    contact.emails.insert("EmailAddress1".into(), email.into());
    contact
}

/// All four communication sources and the directory snapshot feed the model.
#[tokio::test]
async fn candidates_come_from_sent_inbox_calendar_contacts_and_the_directory() {
    let f = fixture().await;
    let at = now();
    f.message(&f.sent, "alice@contoso.test", "Sent Person <sent@remote.test>", at).await;
    f.message(&f.inbox, "Inbox Person <inbox@remote.test>", "alice@contoso.test", at).await;
    let mut event = CalendarItem { subject: "Sync".into(), start: Some(at), end: Some(at), ..Default::default() };
    event.attendees.push(Attendee { name: "Cal Person".into(), email: "cal@remote.test".into(), kind: AttendeeKind::Required, response: ResponseStatus::Unknown });
    f.store
        .create_item(
            f.alice.id,
            f.calendar.id,
            NewItem { item_class: "IPM.Appointment".into(), subject: event.subject.clone(), props: event.to_props(), flags: Flags::default(), keywords: Vec::new() },
        )
        .await
        .unwrap();
    let mut contact = address("contact@remote.test");
    contact.display_name = "Contact Person".into();
    f.add_contact(&f.contacts, &contact).await;
    f.store.create_contact("directory@remote.test", "Directory Contact").await.unwrap();

    let stats = f.run().await;
    let emails: Vec<String> = f.rc_items().await.iter().filter_map(|i| email_of(&i.props).map(str::to_owned)).collect();
    for expected in ["sent@remote.test", "inbox@remote.test", "cal@remote.test", "contact@remote.test", "directory@remote.test"] {
        assert!(emails.iter().any(|e| e == expected), "{expected} missing from {emails:?}");
    }
    assert_eq!(stats.added, emails.len());
}

/// `RecipientCachePopulator.SetContactProperties` and `AddRecipient`: directory metadata, the typed contact
/// fields and the properties OWA's People view reads.
#[tokio::test]
async fn entry_carries_the_exchange_recipient_cache_properties() {
    let f = fixture().await;
    let bob = f.store.create_account("bob@contoso.test", "Bob Directory", None).await.unwrap();
    for (name, value) in [
        (attrs::FIRST_NAME, "Bob"),
        (attrs::LAST_NAME, "Directory"),
        (attrs::COMPANY, "Contoso"),
        (attrs::DEPARTMENT, "Sales"),
        (attrs::TITLE, "Engineer"),
        (attrs::PHONE, "+1 555 0100"),
        (attrs::CITY, "Redmond"),
    ] {
        f.store.set_attr(bob.id, name, value, Source::Local).await.unwrap();
    }
    f.message(&f.inbox, "Bob Directory <bob@contoso.test>", "alice@contoso.test", now()).await;

    let stats = f.run().await;
    assert_eq!(stats.added, 1);
    let item = f.entry("bob@contoso.test").await.expect("entry");
    let contact = Contact::from_props(&item.props);
    assert_eq!(contact.display_name, "Bob Directory");
    assert_eq!(contact.given_name, "Bob");
    assert_eq!(contact.surname, "Directory");
    assert_eq!(contact.company_name, "Contoso");
    assert_eq!(contact.department, "Sales");
    assert_eq!(contact.job_title, "Engineer");
    assert_eq!(contact.phones.get("BusinessPhone").map(String::as_str), Some("+1 555 0100"));
    assert_eq!(contact.addresses.get("Business").map(|a| a.city.as_str()), Some("Redmond"));
    assert_eq!(contact.emails.get("EmailAddress1").map(String::as_str), Some("bob@contoso.test"));
    // ContactSchema properties the typed model keeps in `extra`.
    assert_eq!(item.props["PersonType"], json!(1));
    assert_eq!(item.props["PartnerNetworkId"], json!("RecipientCache"));
    assert_eq!(item.props["Email1AddrType"], json!("SMTP"));
    assert_eq!(item.props["Account"], json!("bob"));
    assert!(item.props["RelevanceScore"].is_number(), "{}", item.props);
    assert!(item.props["GALLinkID"].is_string(), "{}", item.props);
    assert_eq!(item.props["GALLinkState"], json!("Linked"));
    // PersonIdProperty.PersonIdToConversationIndex: 22 bytes, 1 at byte 0 and the 16 id bytes at offset 6.
    let index = BASE64.decode(item.props["ConversationIndex"].as_str().unwrap()).unwrap();
    assert_eq!(index.len(), 22);
    assert_eq!(index[0], 1);
    assert_eq!(item.props["ConversationIndexTracking"], json!(true));
    // One property in the column MAPI reads (PidTagConversationIndex) is the PersonId index.
    assert_eq!(item.conv_index.as_deref(), Some(&index[..]));
}

/// Addresses compare case-insensitively and resolve to one entry.
#[tokio::test]
async fn addresses_are_deduplicated_case_insensitively() {
    let f = fixture().await;
    let at = now();
    f.message(&f.inbox, "Bob <Bob@Remote.Test>", "alice@contoso.test", at).await;
    f.message(&f.sent, "alice@contoso.test", "bob@remote.test", at).await;
    let mut contact = address("BOB@REMOTE.TEST");
    contact.display_name = "Bob Contact".into();
    f.add_contact(&f.contacts, &contact).await;

    f.run().await;
    let items = f.rc_items().await;
    assert_eq!(items.len(), 1, "{:?}", items.iter().map(|i| email_of(&i.props)).collect::<Vec<_>>());
    assert_eq!(email_of(&items[0].props), Some("bob@remote.test"));
    // Two signals outrank the explicit contact with no signal.
    assert_eq!(items[0].props["RelevanceScore"], json!(1));
}

/// `MaximumNumberOfRecipientCacheEntries` = 200.
#[tokio::test]
async fn the_recipient_cache_is_capped_at_200_entries() {
    let f = fixture().await;
    for i in 0..250 {
        f.add_contact(&f.contacts, &address(&format!("c{i:03}@cap.test"))).await;
    }
    f.run().await;
    assert_eq!(f.rc_items().await.len(), 200);
}

/// Entries no longer in the model are hard-deleted (`DeleteItemFlags.HardDelete`), not moved to Deleted Items.
#[tokio::test]
async fn stale_entries_are_purged() {
    let f = fixture().await;
    let folder = f.rc_folder().await;
    let stale = f
        .store
        .create_item(
            f.alice.id,
            folder.id,
            NewItem {
                item_class: "IPM.Contact".into(),
                subject: "Stale".into(),
                props: address("stale@remote.test").to_props(),
                flags: Flags::default(),
                keywords: Vec::new(),
            },
        )
        .await
        .unwrap();

    let stats = f.run().await;
    assert!(stats.deleted >= 1);
    assert!(f.store.item(f.alice.id, stale.id).await.is_err(), "hard-deleted");
    assert!(f.entry("stale@remote.test").await.is_none());
}

/// A second pass updates the entry in place: same item id, no duplicate, and a changed directory display name
/// is written.
#[tokio::test]
async fn update_in_place_keeps_the_item_id() {
    let f = fixture().await;
    let carol = f.store.create_account("carol@contoso.test", "Carol One", None).await.unwrap();
    f.message(&f.inbox, "Carol One <carol@contoso.test>", "alice@contoso.test", now()).await;

    let first = f.run().await;
    assert_eq!(first.added, 1);
    let item = f.entry("carol@contoso.test").await.unwrap();
    let id = item.id;
    assert_eq!(Contact::from_props(&item.props).display_name, "Carol One");

    // An unchanged pass writes nothing and creates no second entry.
    let second = f.run().await;
    assert_eq!((second.added, second.updated), (0, 0));
    let items = f.rc_items().await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, id);

    f.store.set_display_name(carol.id, "Carol Two").await.unwrap();
    let third = f.run().await;
    assert_eq!(third.updated, 1);
    let item = f.entry("carol@contoso.test").await.unwrap();
    assert_eq!(item.id, id, "updated in place");
    assert_eq!(Contact::from_props(&item.props).display_name, "Carol Two");
}

/// The GAL Contacts folder is not part of the model and is never written or deleted.
#[tokio::test]
async fn gal_contacts_folder_is_untouched() {
    let f = fixture().await;
    let gal = f.store.special_folder(f.alice.id, "galcontacts").await.unwrap();
    let mut contact = address("gal@remote.test");
    contact.display_name = "GAL Entry".into();
    let item = f.add_contact(&gal, &contact).await;
    let before = item.props.clone();

    f.message(&f.inbox, "Someone <inbox@remote.test>", "alice@contoso.test", now()).await;
    f.run().await;

    let after = f.store.item(f.alice.id, item.id).await.unwrap();
    assert_eq!(after.props, before);
    assert_eq!(f.store.items(f.alice.id, gal.id).await.unwrap().len(), 1);
    assert!(f.entry("inbox@remote.test").await.is_some());
}
