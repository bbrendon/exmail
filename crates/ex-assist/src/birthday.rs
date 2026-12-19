//! The Birthday Assistant: keeps the Birthdays calendar (`IPF.Appointment.Birthday`, read-only, hidden
//! from most clients) in step with the contacts' birthdays.
//!
//! Exchange's `BirthdayAssistant` is an event-based mailbox assistant: it watches contact item events
//! (`ObjectCreated` / `ObjectModified` with `BirthdayPropertyChanged` / `ObjectDeleted` / `ObjectMoved`) and
//! the Birthdays folder, and changes that folder through `BirthdayAssistantBusinessLogic` and the
//! `Microsoft.Exchange.Entities.BirthdayCalendar` commands. The event that a contact produces is a yearly,
//! all-day, free, never-ending appointment whose subject is `ClientStrings.BirthdaySubject` ("{name}
//! birthday"), with a popup reminder 1080 minutes (18 hours) before the start, in the mailbox owner's time
//! zone, and whose start year is the contact's birth year (1904 when the date cannot be used as a recurrence
//! start, `BirthdayBeforeStoreObjectSavedProxy.OnBeforeStoreObjectSaved`).
//!
//! exmail keeps no mailbox event log and its assistant loop has no per-item event object, so this module
//! reconciles: on a contact-folder change (or the Birthdays folder appearing/disappearing) it reads every
//! contact and every birthday event and creates, updates or hard-deletes events until they agree. That is
//! the same end state as the event commands (`CreateBirthdayEventForContact`, `UpdateBirthdayEventForContact`,
//! `DeleteBirthdayEventForContact`, `UpdateBirthdaysForLinkedContacts`), and it is idempotent.
//!
//! Contacts that are linked to one person (`PersonId`, Exchange's `AllPersonContactsEnumerator`) share one
//! event per birthday date: the group's best-attributed contact (Outlook before Facebook before LinkedIn;
//! `BirthdayContactGroupingProvider.GetAttributionRank`) represents it and the rest are duplicates
//! (`UpdateBirthdaysForLinkedContacts`). A contact without a birthday, or with `NotInBirthdayCalendar` set,
//! gets no event; clearing the birthday or deleting the contact removes it.

use crate::calendar;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, Utc};
use ex_cal::Zone;
use ex_pim::{BusyStatus, CalendarItem, Contact, Recurrence, RecurrencePattern, RecurrenceRange};
use ex_store::{ChangeEvent, Flags, Folder, FolderRole, Item, Store};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Duration as StdDuration;
use tokio::sync::broadcast;
use tracing::{debug, warn};

/// Folder class of the Birthdays default folder (`ObjectClass.IsBirthdayCalendarFolder`,
/// `DefaultFoldersCatalog`); OWA's first run provisions it (`ex-owa` `ensure_birthday_calendar`).
const BIRTHDAY_FOLDER_CLASS: &str = "IPF.Appointment.Birthday";
/// `CreateBirthdayEventForContact.DefaultMinutesBeforeStart`: the assistant's default popup reminder.
const DEFAULT_REMINDER_MINUTES: u32 = 1080;
/// `BirthdayDates.NoBirthday` (`ExDateTime` 1601-01-01 UTC): a contact property value that means "none".
const NO_BIRTHDAY: (i32, u32, u32) = (1601, 1, 1);
/// `Recurrence.MinimumDateForRecurrenceStart`; a birthday at or before it recurs from 1904 instead.
const MIN_RECURRENCE_START: (i32, u32, u32) = (1601, 4, 1);
/// `StorageLimits.CalendarMaxNumberBirthdays`: both `GetAllContacts` and `GetAllEvents` stop at this many rows.
const MAX_BIRTHDAYS: usize = 10_000;
/// `BirthdayEventCommandResult` and the commands look the marker properties up by contact; the markers below
/// are exmail's stored form of Exchange's named properties on the item (`CalendarItemBaseSchema.BirthdayContactId`,
/// `BirthdayContactPersonId`, `BirthdayContactAttributionDisplayName`, `IsBirthdayContactWritable`, `Birthday`).
const MARK_CONTACT: &str = "BirthdayContactId";
const MARK_PERSON: &str = "BirthdayPersonId";
const MARK_BIRTHDAY: &str = "Birthday";
const MARK_ATTRIBUTION: &str = "BirthdayContactAttributionDisplayName";
const MARK_WRITABLE: &str = "IsBirthdayContactWritable";
/// Contact property `ContactSchema.NotInBirthdayCalendar` (set by Exchange's "remove birthday" action).
const CONTACT_HIDE: &str = "NotInBirthdayCalendar";
/// Exchange's store attribution for a contact that lives in this mailbox.
const ATTRIBUTION_OUTLOOK: &str = "Outlook";

/// Runs the assistant until the store's change feed closes. The server spawns this once.
///
/// Exchange replays the mailbox event history when an `EventBasedAssistant` starts; exmail has no event log,
/// so the first pass reconciles every mailbox against its current contents.
pub async fn run(store: Store) -> crate::Result<()> {
    let mut rx = store.subscribe();
    resync_all(&store).await;
    loop {
        let ev = match rx.recv().await {
            Ok(ev) => ev,
            Err(broadcast::error::RecvError::Lagged(n)) => {
                warn!(skipped = n, "BirthdayAssistant fell behind; reconciling every mailbox");
                resync_all(&store).await;
                continue;
            }
            Err(broadcast::error::RecvError::Closed) => return Ok(()),
        };
        let mut accounts: HashSet<i64> = HashSet::new();
        if interesting(&store, ev).await {
            accounts.insert(ev.account_id);
        }
        // A contact import produces one event per item; coalesce the burst into a single reconciliation. Cap
        // the batch so a constant stream of events cannot postpone the work indefinitely.
        for _ in 0..32 {
            match tokio::time::timeout(StdDuration::from_millis(150), rx.recv()).await {
                Ok(Ok(ev)) => {
                    if interesting(&store, ev).await {
                        accounts.insert(ev.account_id);
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    resync_all(&store).await;
                    accounts.clear();
                    break;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => return Ok(()),
                Err(_) => break,
            }
        }
        for account in accounts {
            if let Err(e) = sync_account(&store, account).await {
                warn!(account, error = %e, "BirthdayAssistant reconciliation failed");
            }
        }
    }
}

async fn resync_all(store: &Store) {
    match store.accounts().await {
        Ok(accounts) => {
            for a in accounts {
                if let Err(e) = sync_account(store, a.id).await {
                    warn!(account = a.id, error = %e, "BirthdayAssistant startup reconciliation failed");
                }
            }
        }
        Err(e) => warn!(error = %e, "BirthdayAssistant could not list the mailboxes"),
    }
}

/// Whether a change can affect a mailbox's birthday events: an item in a contacts folder, or a folder
/// hierarchy change (the Birthdays folder can be created or removed at any time). Changes made by the
/// assistant itself land in the Birthdays folder and are deliberately not interesting, which keeps it from
/// waking on its own writes.
async fn interesting(store: &Store, ev: ChangeEvent) -> bool {
    let Some(folder_id) = ev.folder_id else { return true };
    match store.folder(ev.account_id, folder_id).await {
        Ok(f) => is_contacts_folder(&f),
        // The folder is gone (its deletion is a hierarchy change); nothing to reconcile for it.
        Err(_) => false,
    }
}

fn is_contacts_folder(f: &Folder) -> bool {
    f.folder_class.to_ascii_lowercase().starts_with("ipf.contact")
}

/// Reconciles one mailbox's birthday events with its contacts. Public so tests and other callers can run the
/// assistant's work directly. Does nothing unless the mailbox has a Birthdays folder
/// (`BirthdayCalendar.UserHasBirthdayCalendarFolder`).
pub async fn sync_account(store: &Store, account: i64) -> crate::Result<()> {
    let folders = store.folders(account).await?;
    let Some(birthday_folder) = folders.iter().find(|f| f.folder_class.eq_ignore_ascii_case(BIRTHDAY_FOLDER_CLASS)).cloned() else {
        debug!(account, "BirthdayAssistant: no Birthdays calendar, nothing to do");
        return Ok(());
    };
    let (zone, zone_name) = mailbox_zone(store, account).await;
    let contacts = read_contacts(store, account, &folders).await?;
    let desired = desired_events(&contacts);
    let existing = read_birthday_events(store, account, &birthday_folder).await?;
    reconcile(store, account, birthday_folder.id, &zone, &zone_name, &desired, existing).await
}

/// A contact as the assistant needs it: the item, its birthday, and the values that decide whether and as
/// whom it gets an event.
struct ContactRecord {
    item: Item,
    contact: Contact,
    /// `PersonId` as a marker string (stored conversation index, else unique per item).
    person: String,
    /// `ContactSchema.NotInBirthdayCalendar`: the user removed this contact's birthday from the calendar.
    hidden: bool,
    /// `BirthdayContactGroupingProvider.GetAttributionRank`.
    attribution_rank: i32,
    attribution: String,
    /// `CoreObjectSchema.CreationTime`; the item's store time stands in for it.
    created: DateTime<Utc>,
}

impl ContactRecord {
    fn birthday(&self) -> Option<DateTime<Utc>> {
        self.contact.birthday
    }

    /// `UpdateBirthdaysForLinkedContacts.ShouldContactHaveBirthdayEvent`.
    fn should_have_event(&self) -> bool {
        let Some(b) = self.birthday() else { return false };
        !self.hidden && !is_no_birthday(b)
    }

    fn display_name(&self) -> String {
        // `StoreObjectSchema.DisplayName`, then Contact.display()'s FileAs/"Given Surname" fallback.
        if !self.contact.display_name.trim().is_empty() { self.contact.display_name.trim().to_owned() } else { self.contact.display() }
    }
}

/// One event the mailbox should have.
struct DesiredEvent {
    contact_id: i64,
    person: String,
    birthday: DateTime<Utc>,
    subject: String,
    attribution: String,
}

async fn read_contacts(store: &Store, account: i64, folders: &[Folder]) -> crate::Result<Vec<ContactRecord>> {
    let mut out = Vec::new();
    'folders: for folder in folders.iter().filter(|f| is_contacts_folder(f)) {
        for item in store.items(account, folder.id).await? {
            if item.flags.contains(Flags::ASSOCIATED) || !item.item_class.to_ascii_lowercase().starts_with("ipm.contact") {
                continue;
            }
            if out.len() >= MAX_BIRTHDAYS {
                break 'folders;
            }
            let contact = Contact::from_props(&item.props);
            let person = person_marker(&item.props).unwrap_or_else(|| format!("item:{}", item.id));
            let hide = item.props.get(CONTACT_HIDE).and_then(Value::as_bool).unwrap_or(false);
            let attribution = item
                .props
                .get("AttributionDisplayName")
                .or_else(|| item.props.get("Attribution"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(ATTRIBUTION_OUTLOOK)
                .to_owned();
            let attribution_rank = attribution_rank(&attribution);
            let created = item.received_at;
            out.push(ContactRecord { item, contact, person, hidden: hide, attribution_rank, attribution, created });
        }
    }
    Ok(out)
}

fn attribution_rank(attribution: &str) -> i32 {
    if attribution.eq_ignore_ascii_case("Outlook") {
        0
    } else if attribution.eq_ignore_ascii_case("Facebook") {
        1
    } else if attribution.eq_ignore_ascii_case("LinkedIn") {
        2
    } else {
        100
    }
}

/// `PersonIdProperty.ConversationIndexToPersonId`: the 16 `PersonId` bytes at offset 6 of a contact's stored
/// `ConversationIndex` (`PidTagConversationIndex`). Contacts of one person share it (manual linking rewrites it).
fn person_marker(props: &Value) -> Option<String> {
    let raw = BASE64.decode(props.get("ConversationIndex")?.as_str()?).ok()?;
    if raw.len() < 22 {
        return None;
    }
    let bytes: [u8; 16] = raw[6..22].try_into().ok()?;
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// `SyncBirthdayCalendar`/`UpdateBirthdaysForLinkedContacts`: one event per person and birthday date. Groups
/// are formed by `PersonId`, then by the comparable birthday ("month day"), and the best contact of each
/// birthday group (attribution rank, then creation time) represents it (`BirthdayContactGroupingProvider`).
fn desired_events(contacts: &[ContactRecord]) -> Vec<DesiredEvent> {
    let mut by_person: HashMap<&str, Vec<&ContactRecord>> = HashMap::new();
    for c in contacts {
        by_person.entry(c.person.as_str()).or_default().push(c);
    }
    let mut people: Vec<&str> = by_person.keys().copied().collect();
    people.sort_unstable();
    let mut out = Vec::new();
    for person in people {
        let mut group = by_person[person].clone();
        group.sort_by(|a, b| {
            (a.attribution_rank, a.created, a.item.id).cmp(&(b.attribution_rank, b.created, b.item.id))
        });
        // BirthdayContactGroupingProvider groups even contacts without a birthday (key null); only groups with
        // an eligible contact get an event.
        // `BirthdayContactGroupingProvider.GetComparableBirthday`: "month day", not the year.
        let mut dates: Vec<((u32, u32), Vec<&ContactRecord>)> = Vec::new();
        for c in group {
            let key = c.birthday().map(|b| (b.month(), b.day())).unwrap_or((0, 0));
            match dates.iter_mut().find(|(k, _)| *k == key) {
                Some((_, list)) => list.push(c),
                None => dates.push((key, vec![c])),
            }
        }
        for (_, members) in dates {
            if let Some(rep) = members.iter().find(|c| c.should_have_event()) {
                let birthday = rep.birthday().expect("eligible contacts have a birthday");
                out.push(DesiredEvent {
                    contact_id: rep.item.id,
                    person: rep.person.clone(),
                    birthday,
                    subject: format!("{} birthday", rep.display_name()),
                    attribution: rep.attribution.clone(),
                });
            }
        }
    }
    out
}

struct ExistingEvent {
    item: Item,
    cal: CalendarItem,
    contact_id: Option<i64>,
    person: Option<String>,
    birthday: Option<DateTime<Utc>>,
}

async fn read_birthday_events(store: &Store, account: i64, folder: &Folder) -> crate::Result<Vec<ExistingEvent>> {
    let mut out = Vec::new();
    for item in store.items(account, folder.id).await? {
        if out.len() >= MAX_BIRTHDAYS {
            break;
        }
        if item.flags.contains(Flags::ASSOCIATED) || !calendar::is_calendar_class(&item.item_class) {
            continue;
        }
        let contact_id = item.props.get(MARK_CONTACT).and_then(Value::as_str).and_then(|s| s.parse::<i64>().ok());
        let person = item.props.get(MARK_PERSON).and_then(Value::as_str).map(str::to_owned);
        // Only items the assistant made (or Exchange's equivalent properties) are its to manage.
        if contact_id.is_none() && person.is_none() {
            continue;
        }
        let birthday = item.props.get(MARK_BIRTHDAY).and_then(Value::as_str).and_then(parse_iso);
        let cal = CalendarItem::from_props(&item.props);
        out.push(ExistingEvent { item, cal, contact_id, person, birthday });
    }
    Ok(out)
}

async fn reconcile(
    store: &Store,
    account: i64,
    folder: i64,
    zone: &Zone,
    zone_name: &str,
    desired: &[DesiredEvent],
    existing: Vec<ExistingEvent>,
) -> crate::Result<()> {
    let mut claimed: HashSet<i64> = HashSet::new();
    for d in desired {
        // `FindBirthdayEventsForContact` first, then `FindUnclaimedBirthdayEventsForPersonId`.
        let found = existing
            .iter()
            .find(|e| !claimed.contains(&e.item.id) && e.contact_id == Some(d.contact_id))
            .or_else(|| {
                existing.iter().find(|e| {
                    !claimed.contains(&e.item.id)
                        && e.person.as_deref() == Some(d.person.as_str())
                        && e.birthday.is_some_and(|b| (b.month(), b.day()) == (d.birthday.month(), d.birthday.day()))
                })
            });
        match found {
            Some(e) => {
                claimed.insert(e.item.id);
                let cal = event_item(d, zone, zone_name, Some(&e.cal));
                let changed = e.cal.subject != cal.subject
                    || e.birthday != Some(d.birthday)
                    || e.contact_id != Some(d.contact_id)
                    || e.person.as_deref() != Some(d.person.as_str())
                    || e.cal.extra.get(MARK_ATTRIBUTION).and_then(Value::as_str) != Some(d.attribution.as_str())
                    || e.cal.recurrence != cal.recurrence
                    || e.cal.start != cal.start
                    || e.cal.end != cal.end;
                if changed {
                    calendar::save(store, account, &e.item, &cal).await?;
                }
            }
            None => {
                let cal = event_item(d, zone, zone_name, None);
                calendar::create(store, account, folder, &cal).await?;
            }
        }
    }
    // Events whose contact is gone (or whose birthday was cleared) are hard-deleted
    // (`DeleteBirthdayEvents`: `DeleteItemFlags.HardDelete`).
    for e in existing {
        if !claimed.contains(&e.item.id) {
            store.purge_item(account, e.item.id).await?;
        }
    }
    Ok(())
}

/// Builds the appointment for a contact: `BirthdayContactToEventConverter` sets subject, birthday, person,
/// contact id and attribution; `BirthdayBeforeStoreObjectSavedProxy` makes it a yearly all-day free series
/// starting at local midnight and sets the reminder; on create
/// `CreateBirthdayEventForContact` gives it the 1080-minute default popup reminder.
fn event_item(d: &DesiredEvent, zone: &Zone, zone_name: &str, existing: Option<&CalendarItem>) -> CalendarItem {
    let mut cal = existing.cloned().unwrap_or_default();
    let (start, end) = birthday_bounds(d.birthday, zone);
    if cal.uid.is_empty() {
        cal.uid = uuid::Uuid::new_v4().to_string();
    }
    cal.subject = d.subject.clone();
    cal.start = Some(start);
    cal.end = Some(end);
    cal.all_day = true;
    cal.busy = BusyStatus::Free;
    cal.recurrence = Some(Recurrence {
        pattern: RecurrencePattern::YearlyByDate { month: d.birthday.month() as u8, day: d.birthday.day() as u8 },
        interval: 1,
        range: RecurrenceRange::NoEnd,
        first_day_of_week: None,
    });
    cal.timezone = Some(zone_name.to_owned());
    if existing.is_none() {
        cal.reminder_minutes = Some(DEFAULT_REMINDER_MINUTES);
    }
    // `CalendarItemAccessors`/`BirthdayEventTranslator` keep these on the item; they identify the source contact.
    let extra: &mut Map<String, Value> = &mut cal.extra;
    extra.insert(MARK_CONTACT.into(), json!(d.contact_id.to_string()));
    extra.insert(MARK_PERSON.into(), json!(d.person));
    extra.insert(MARK_BIRTHDAY.into(), json!(iso(d.birthday)));
    extra.insert(MARK_ATTRIBUTION.into(), json!(d.attribution));
    extra.insert(MARK_WRITABLE.into(), json!(true));
    cal
}

/// Start and end of the event: local midnight of the birthday's month and day in the mailbox time zone. The
/// year is the birth year, or 1904 when the value cannot start a recurrence (1604 and dates at or before
/// 1601-04-01; `BirthdayBeforeStoreObjectSavedProxy.OnBeforeStoreObjectSaved`).
fn birthday_bounds(birthday: DateTime<Utc>, zone: &Zone) -> (DateTime<Utc>, DateTime<Utc>) {
    let month = birthday.month();
    let day = birthday.day();
    let min = NaiveDate::from_ymd_opt(MIN_RECURRENCE_START.0, MIN_RECURRENCE_START.1, MIN_RECURRENCE_START.2).expect("valid minimum date");
    let year = if birthday.year() == 1604 || birthday.date_naive() <= min { 1904 } else { birthday.year() };
    let date = NaiveDate::from_ymd_opt(year, month, day).unwrap_or_else(|| NaiveDate::from_ymd_opt(year, month, 1).expect("valid month"));
    let start = zone.local_to_utc(date.and_time(NaiveTime::MIN));
    let end = zone.local_to_utc((date + Duration::days(1)).and_time(NaiveTime::MIN));
    (start, end)
}

/// `BirthdayDates.NoBirthday`: 1601-01-01 UTC.
fn is_no_birthday(b: DateTime<Utc>) -> bool {
    (b.year(), b.month(), b.day()) == NO_BIRTHDAY
}

/// The mailbox owner's time zone: `TimeZoneHelper.GetUserTimeZone` reads the `timezone` entry of the
/// `OWA.UserOptions` user configuration. A mailbox that has not chosen one falls back to UTC (the store has
/// no session time zone of its own).
async fn mailbox_zone(store: &Store, account: i64) -> (Zone, String) {
    let name = owa_time_zone(store, account).await;
    match name.as_deref().and_then(Zone::resolve) {
        Some(zone) => (zone, name.unwrap_or_else(|| "UTC".into())),
        None => (Zone::utc(), "UTC".into()),
    }
}

async fn owa_time_zone(store: &Store, account: i64) -> Option<String> {
    let root = store.folder_by_role(account, FolderRole::Root).await.ok()?;
    let key = format!("userconfig.{}.OWA.UserOptions", root.id);
    let cfg = store.get_config(account, &key).await.ok()??;
    for e in cfg.get("dictionary")?.as_array()? {
        if e.pointer("/key/values/0").and_then(Value::as_str) == Some("timezone") {
            return e.pointer("/value/values/0").and_then(Value::as_str).map(str::to_owned);
        }
    }
    None
}

fn iso(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn parse_iso(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    let owned;
    let s = if s.ends_with('Z') || s.contains('+') {
        s
    } else {
        owned = format!("{s}Z");
        &owned
    };
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc))
}
