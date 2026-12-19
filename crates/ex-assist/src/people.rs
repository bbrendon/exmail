//! The Recipient Cache population assistant: keeps the hidden `Recipient Cache` folder
//! (`DefaultFolderType.RecipientCache`, `IPF.Contact.RecipientCache`) in step with the people a mailbox
//! communicates with, which is what OWA's People view and the From Favorite Senders folder read.
//!
//! Exchange fills that folder from its People Relevance model: explicit contacts, the organization's directory
//! contacts, Sent Items, Inbox and calendar signals (`PeopleModelProcessor.ReadExplicitContacts` /
//! `ReadActiveDirectoryContacts` / `ReadSentItems` / `ReadInboxItems` / `ReadCalendarItems`), then writes one
//! `IPM.Contact` per relevant person (`RecipientCachePopulator.AddRecipient` / `ChangeRecipient` /
//! `SetContactProperties`), caps the folder at `MaximumNumberOfRecipientCacheEntries` and hard-deletes the
//! entries that are no longer in the model (`DeleteRecipients`, `DeleteItemFlags.HardDelete`).
//!
//! exmail has no inference model or checkpointed readers, so this module reconciles: it gathers the same signals
//! with a bounded scan, ranks them by frequency and recency, and diffs the result against the folder's current
//! contacts by `EmailAddress1`. Creation and update in place keep each entry's item id; stale entries are
//! purged. The end state is the one Exchange's assistant produces, and it is idempotent.
//!
//! The GAL Contacts folder is deliberately not touched: no Exchange code populates it
//! (`RefreshGALContactsFolder` only enriches the Recipient Cache from AD).

use crate::calendar;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chrono::{DateTime, Utc};
use ex_directory::{Snapshot, Target};
use ex_pim::Contact;
use ex_store::{Folder, FolderRole, Item, NewItem, Store, attrs};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;
use tracing::{debug, warn};

/// The store key of `DefaultFolderType.RecipientCache` (48).
const RECIPIENT_CACHE: &str = "recipientcache";
/// `PeopleRelevance.settings.ini` `MaximumNumberOfRecipientCacheEntries` (the default; 1600 for a full cache,
/// 16000 with the multi-step flight).
const MAX_ENTRIES: usize = 200;
/// Bound the per-folder source scan: Exchange's readers stop at their checkpoint and `MaxItems`, exmail rescans
/// the newest items on every pass. 2000 messages per folder is well past the signal of a normal mailbox.
const MAX_SOURCE_ITEMS: usize = 2000;
/// How often the assistant runs. Exchange's `PeopleRelevanceMultiStepAssistant` is a time-based assistant on a
/// daily work cycle (`TimeBasedAssistants.settings.ini`); exmail recalculates more often because it has no
/// per-mailbox checkpoint, and 30 minutes keeps the visible People view fresh without touching the request path.
const RUN_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// `WellKnownNetworkNames.RecipientCache`: marks the cache contacts Exchange created.
const PARTNER_NETWORK: &str = "RecipientCache";
/// The Exchange default person type (`ContactSchema.PersonType` `Person`).
const PERSON_TYPE: i64 = 1;

/// What one mailbox's population pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// People in the model after merging (before the `MaximumNumberOfRecipientCacheEntries` cut).
    pub candidates: usize,
    pub added: usize,
    pub updated: usize,
    pub deleted: usize,
}

/// One person from the directory snapshot, indexed by every SMTP address that reaches them.
#[derive(Debug, Clone, Default)]
struct DirectoryPerson {
    display_name: String,
    alias: String,
    /// `RecipientSchema` attributes (`company`, `title`, `phone`, ...; see [`ex_store::attrs`]).
    attrs: BTreeMap<String, String>,
    /// The primary SMTP address of a mailbox (aliases resolve to it); `None` for a mail contact.
    primary: Option<String>,
}

/// The directory's people, built once per assistant pass and shared by every mailbox.
#[derive(Debug, Clone, Default)]
pub struct DirectoryIndex {
    /// Lower-case SMTP address (primary or alias) of an account, or the address of a mail contact.
    people: HashMap<String, DirectoryPerson>,
    /// Mail contacts the mailbox does not have a signal for yet: Exchange's "AD org contacts" are always in the
    /// model, so they always get an entry (`PeopleModelProcessor.ReadActiveDirectoryContacts`).
    contacts: Vec<(String, DirectoryPerson)>,
    /// Distribution-group addresses: the Recipient Cache holds people, not lists (`InferenceRecipient`).
    groups: HashSet<String>,
}

impl DirectoryIndex {
    /// Indexes the accounts, mail contacts and group addresses of a directory snapshot.
    pub fn new(snapshot: &Snapshot) -> Self {
        let mut index = Self::default();
        for target in snapshot.filter_recipients(None) {
            match target {
                Target::Account(_) => {
                    let Some(facts) = snapshot.facts(target) else { continue };
                    let person = DirectoryPerson {
                        display_name: facts.display_name,
                        alias: facts.alias,
                        attrs: facts.attrs,
                        primary: facts.primary,
                    };
                    for address in facts.addresses {
                        index.people.entry(address.to_ascii_lowercase()).or_insert_with(|| person.clone());
                    }
                }
                Target::Contact(_) => {
                    let Some(facts) = snapshot.facts(target) else { continue };
                    let Some(address) = facts.external else { continue };
                    let person = DirectoryPerson {
                        display_name: facts.display_name,
                        alias: facts.alias,
                        attrs: facts.attrs,
                        primary: None,
                    };
                    index.people.entry(address.to_ascii_lowercase()).or_insert_with(|| person.clone());
                    if !facts.hidden {
                        index.contacts.push((address.to_ascii_lowercase(), person));
                    }
                }
                Target::Group(_) => {
                    if let Some(facts) = snapshot.facts(target) {
                        index.groups.extend(facts.addresses.into_iter().map(|a| a.to_ascii_lowercase()));
                    }
                }
                Target::PublicFolder(_) => {}
            }
        }
        index
    }

    fn person(&self, address: &str) -> Option<&DirectoryPerson> {
        self.people.get(address)
    }

    fn is_group(&self, address: &str) -> bool {
        self.groups.contains(address)
    }
}

/// Runs the assistant until the server stops it: one pass at startup and every [`RUN_INTERVAL`] after that,
/// every mailbox in turn, off the request path. An account's failure is logged and the others still run.
pub async fn run(store: Store, directory: ex_directory::Directory) -> crate::Result<()> {
    let mut tick = tokio::time::interval(RUN_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let snapshot = match directory.snapshot().await {
            Ok(snapshot) => snapshot,
            Err(e) => {
                warn!(error = %e, "RecipientCachePopulator could not read the directory");
                continue;
            }
        };
        let index = DirectoryIndex::new(&snapshot);
        let accounts = match store.accounts().await {
            Ok(accounts) => accounts,
            Err(e) => {
                warn!(error = %e, "RecipientCachePopulator could not list the mailboxes");
                continue;
            }
        };
        let mut total = Stats::default();
        let mailboxes = accounts.len();
        for account in accounts {
            match populate_recipient_cache(&store, &index, account.id).await {
                Ok(stats) => {
                    total.candidates += stats.candidates;
                    total.added += stats.added;
                    total.updated += stats.updated;
                    total.deleted += stats.deleted;
                    if stats.added + stats.updated + stats.deleted > 0 {
                        debug!(
                            account = account.id,
                            candidates = stats.candidates,
                            added = stats.added,
                            updated = stats.updated,
                            deleted = stats.deleted,
                            "RecipientCachePopulator pass"
                        );
                    }
                }
                Err(e) => warn!(account = account.id, error = %e, "RecipientCachePopulator failed for a mailbox"),
            }
        }
        debug!(
            mailboxes,
            candidates = total.candidates,
            added = total.added,
            updated = total.updated,
            deleted = total.deleted,
            "RecipientCachePopulator sweep complete"
        );
    }
}

/// A candidate person gathered from one of the model's sources.
#[derive(Debug, Default, Clone)]
struct Candidate {
    /// Lower-case SMTP address; after merging with the directory this is the primary address.
    address: String,
    /// A display name seen next to the address (a calendar attendee's name, an explicit contact's name).
    display: Option<String>,
    /// The explicit contact the address came from, if any: its name parts and phones fill gaps the directory
    /// does not have.
    seed: Option<Contact>,
    directory: Option<DirectoryPerson>,
    /// Number of messages/events the address appeared in.
    frequency: u32,
    last_seen: Option<DateTime<Utc>>,
}

#[derive(Default)]
struct Candidates {
    by_address: HashMap<String, Candidate>,
}

impl Candidates {
    /// A communication signal: the address occurred in a message or a calendar item.
    fn touch(&mut self, raw: &str, at: Option<DateTime<Utc>>, display: Option<&str>) {
        let Some(address) = normalize_address(raw) else { return };
        let candidate = self.by_address.entry(address.clone()).or_insert_with(|| Candidate { address, ..Candidate::default() });
        candidate.frequency = candidate.frequency.saturating_add(1);
        if let Some(at) = at {
            candidate.last_seen = Some(candidate.last_seen.map_or(at, |seen| seen.max(at)));
        }
        set_display(candidate, display);
    }

    /// A person who is in the model without a communication signal: an explicit contact or a directory
    /// contact (`ExplicitRelevanceContact`, `ActiveDirectoryIndexEntry`).
    fn seed(&mut self, raw: &str, display: Option<&str>, contact: Option<&Contact>) {
        let Some(address) = normalize_address(raw) else { return };
        let candidate = self.by_address.entry(address.clone()).or_insert_with(|| Candidate { address, ..Candidate::default() });
        set_display(candidate, display);
        if candidate.seed.is_none() {
            candidate.seed = contact.cloned();
        }
    }
}

fn set_display(candidate: &mut Candidate, display: Option<&str>) {
    if candidate.display.is_none()
        && let Some(display) = display.map(str::trim).filter(|d| !d.is_empty())
    {
        candidate.display = Some(display.to_owned());
    }
}

/// `SmtpAddress`-ish normalisation: trim, drop an `smtp:`/`mailto:` prefix and an angle-bracket display name,
/// reject anything that is not a plain address, and lower-case it (addresses compare case-insensitively).
fn normalize_address(raw: &str) -> Option<String> {
    let address = raw.trim();
    let address = strip_prefix_ci(address, "smtp:").or_else(|| strip_prefix_ci(address, "mailto:")).unwrap_or(address);
    let address = match address.rfind('<') {
        Some(open) => address.get(open + 1..)?.trim_end_matches('>'),
        None => address,
    };
    let address = address.trim().trim_matches('"');
    if address.is_empty() || !address.contains('@') || address.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if address.contains('<') || address.contains('>') || address.contains(',') || address.contains(';') {
        return None;
    }
    Some(address.to_ascii_lowercase())
}

fn strip_prefix_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    value.get(..prefix.len()).filter(|p| p.eq_ignore_ascii_case(prefix)).map(|_| &value[prefix.len()..])
}

/// Splits a stored `To`/`From` column (mail addresses joined by ", ") into addresses.
fn address_list(raw: &str) -> impl Iterator<Item = &str> {
    raw.split([',', ';']).map(str::trim).filter(|a| !a.is_empty())
}

/// Rebuilds one mailbox's Recipient Cache. Public so tests and other callers can run the assistant's work
/// directly. Returns the pass counts.
pub async fn populate_recipient_cache(store: &Store, directory: &DirectoryIndex, account_id: i64) -> crate::Result<Stats> {
    let folder = match store.special_folder(account_id, RECIPIENT_CACHE).await {
        Ok(folder) => folder,
        Err(ex_store::Error::NotFound) => {
            debug!(account = account_id, "RecipientCachePopulator: no Recipient Cache folder");
            return Ok(Stats::default());
        }
        Err(e) => return Err(e.into()),
    };
    let own = own_addresses(store, account_id).await?;
    let candidates = gather_candidates(store, directory, account_id).await?;
    let mut model = merge_candidates(candidates, &own, directory);
    // `RecipientCachePopulator.Populate`: the model is ordered by relevance and cut at
    // `MaximumNumberOfRecipientCacheEntries` before it is compared with the folder.
    model.sort_by(|a, b| {
        b.frequency
            .cmp(&a.frequency)
            .then_with(|| b.last_seen.cmp(&a.last_seen))
            .then_with(|| b.seed.is_some().cmp(&a.seed.is_some()))
            .then_with(|| b.directory.is_some().cmp(&a.directory.is_some()))
            .then_with(|| a.address.cmp(&b.address))
    });
    let candidates = model.len();
    model.truncate(MAX_ENTRIES);

    let (mut current, mut stats) = read_recipient_cache(store, account_id, folder.id).await?;
    for (position, candidate) in model.iter().enumerate() {
        // The relevance score is the model rank: lower is more relevant, and the reader sorts it ascending
        // (`RecipientCacheReader.GetItemQuery`), so the People view lists the best matches first.
        let score = position as i64 + 1;
        let contact = contact_for(candidate, score);
        let display = display_of(candidate);
        let props = contact.to_props();
        // PersonId is the conversation index (`PersonIdProperty`): the column MAPI reads must agree with props.
        let index = conversation_index(&person_id(&candidate.address)).to_vec();
        match current.remove(&candidate.address) {
            Some(existing) => {
                if existing.subject != display || existing.props != props || existing.conv_index.as_deref() != Some(&index[..]) {
                    store.update_props_with_conv_index(account_id, existing.id, &display, &props, Some(&index)).await?;
                    stats.updated += 1;
                }
            }
            None => {
                store
                    .create_item_with_conv_index(
                        account_id,
                        folder.id,
                        NewItem {
                            item_class: ex_pim::CLASS_CONTACT.to_owned(),
                            subject: display,
                            props,
                            flags: ex_store::Flags::default(),
                            keywords: Vec::new(),
                        },
                        Some(index),
                    )
                    .await?;
                stats.added += 1;
            }
        }
    }
    // Entries no longer in the model are hard-deleted (`RecipientCachePopulator.DeleteRecipients`,
    // `DeleteItemFlags.HardDelete`), not soft-deleted into Recoverable Items.
    for item in current.into_values() {
        store.purge_item(account_id, item.id).await?;
        stats.deleted += 1;
    }
    stats.candidates = candidates;
    Ok(stats)
}

async fn own_addresses(store: &Store, account_id: i64) -> crate::Result<HashSet<String>> {
    let mut own: HashSet<String> = store.addresses(account_id).await?.into_iter().map(|a| a.to_ascii_lowercase()).collect();
    own.insert(store.account(account_id).await?.primary_address.to_ascii_lowercase());
    Ok(own)
}

/// A well-known folder, `None` when this mailbox does not have it (a role it never provisioned).
async fn role_folder(store: &Store, account_id: i64, role: FolderRole) -> crate::Result<Option<Folder>> {
    match store.folder_by_role(account_id, role).await {
        Ok(folder) => Ok(Some(folder)),
        Err(ex_store::Error::NotFound) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

async fn gather_candidates(store: &Store, directory: &DirectoryIndex, account_id: i64) -> crate::Result<Candidates> {
    let mut candidates = Candidates::default();

    // Explicit contacts (`PeopleModelProcessor.ReadExplicitContacts`): user contact folders, not the people
    // folders Exchange (and this assistant) maintains.
    let folders = store.folders_all(account_id).await?;
    for folder in folders.iter().filter(|f| is_explicit_contacts_folder(f)) {
        for item in store.items_newest(account_id, folder.id, MAX_SOURCE_ITEMS as i64).await? {
            if !is_contact_class(&item.item_class) {
                continue;
            }
            let contact = Contact::from_props(&item.props);
            let display = contact.display();
            for address in contact.emails.values().filter(|e| !e.is_empty()) {
                candidates.seed(address, Some(&display), Some(&contact));
            }
        }
    }

    // Sent Items (`ReadSentItems`): everyone the mailbox wrote to.
    if let Some(folder) = role_folder(store, account_id, FolderRole::SentItems).await? {
        for item in store.items_newest(account_id, folder.id, MAX_SOURCE_ITEMS as i64).await? {
            let at = item.sent_at.unwrap_or(item.received_at);
            for address in address_list(&item.to_addrs) {
                candidates.touch(address, Some(at), None);
            }
        }
    }

    // Inbox (`ReadInboxItems`): everyone who wrote to the mailbox.
    if let Some(folder) = role_folder(store, account_id, FolderRole::Inbox).await? {
        for item in store.items_newest(account_id, folder.id, MAX_SOURCE_ITEMS as i64).await? {
            let at = item.received_at;
            for address in address_list(&item.from_addr) {
                candidates.touch(address, Some(at), None);
            }
        }
    }

    // Calendar (`ReadCalendarItems`): organizers and attendees.
    match calendar::entries(store, account_id).await {
        Ok((_, entries)) => {
            for entry in newest(entries, MAX_SOURCE_ITEMS) {
                let at = Some(entry.item.received_at);
                if let Some(organizer) = &entry.cal.organizer {
                    candidates.touch(&organizer.email, at, Some(&organizer.name));
                }
                for attendee in &entry.cal.attendees {
                    candidates.touch(&attendee.email, at, Some(&attendee.name));
                }
            }
        }
        Err(ex_store::Error::NotFound) => {}
        Err(e) => return Err(e.into()),
    }

    // The directory's mail contacts (`ReadActiveDirectoryContacts`): always in the model, even without a signal.
    for (address, person) in &directory.contacts {
        candidates.seed(address, Some(&person.display_name), None);
    }
    Ok(candidates)
}

fn is_explicit_contacts_folder(folder: &Folder) -> bool {
    folder.folder_class.to_ascii_lowercase().starts_with("ipf.contact") && folder.special.is_none()
}

fn is_contact_class(class: &str) -> bool {
    class.to_ascii_lowercase().starts_with("ipm.contact")
}

fn newest<T>(items: Vec<T>, cap: usize) -> Vec<T> {
    let skip = items.len().saturating_sub(cap);
    items.into_iter().skip(skip).collect()
}

/// Merges candidates that resolve to the same directory person (an account's aliases and primary address are
/// one person) and drops the mailbox's own addresses and distribution lists.
fn merge_candidates(candidates: Candidates, own: &HashSet<String>, directory: &DirectoryIndex) -> Vec<Candidate> {
    let mut merged: HashMap<String, Candidate> = HashMap::new();
    for candidate in candidates.by_address.into_values() {
        if directory.is_group(&candidate.address) {
            continue;
        }
        let person = directory.person(&candidate.address).cloned();
        let address = person.as_ref().and_then(|p| p.primary.clone()).unwrap_or_else(|| candidate.address.clone());
        if own.contains(&address) || own.contains(&candidate.address) {
            continue;
        }
        let candidate = Candidate { address: address.clone(), directory: person, ..candidate };
        match merged.entry(address) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                existing.frequency = existing.frequency.saturating_add(candidate.frequency);
                existing.last_seen = match (existing.last_seen, candidate.last_seen) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                if existing.display.is_none() {
                    existing.display = candidate.display;
                }
                if existing.seed.is_none() {
                    existing.seed = candidate.seed;
                }
                if existing.directory.is_none() {
                    existing.directory = candidate.directory;
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(candidate);
            }
        }
    }
    merged.into_values().collect()
}

/// `RecipientCachePopulator.SetContactProperties`, plus the add path's `Email1EmailAddress` and
/// `EmailAddresses[Email1] = Participant(display, address, "SMTP")` (`AddRecipient`).
fn contact_for(candidate: &Candidate, score: i64) -> Contact {
    let mut contact = Contact::default();
    if let Some(seed) = &candidate.seed {
        contact.given_name = seed.given_name.clone();
        contact.surname = seed.surname.clone();
        contact.company_name = seed.company_name.clone();
        contact.department = seed.department.clone();
        contact.job_title = seed.job_title.clone();
        contact.office_location = seed.office_location.clone();
        contact.phones = seed.phones.clone();
        contact.im = seed.im.clone();
        if let Some(address) = seed.addresses.get("Business") {
            contact.addresses.insert("Business".into(), address.clone());
        }
    }
    if let Some(person) = &candidate.directory {
        let attr = |name: &str| person.attrs.get(name).map(String::as_str).filter(|v| !v.is_empty());
        if let Some(v) = attr(attrs::FIRST_NAME) {
            contact.given_name = v.to_owned();
        }
        if let Some(v) = attr(attrs::LAST_NAME) {
            contact.surname = v.to_owned();
        }
        if let Some(v) = attr(attrs::COMPANY) {
            contact.company_name = v.to_owned();
        }
        if let Some(v) = attr(attrs::DEPARTMENT) {
            contact.department = v.to_owned();
        }
        if let Some(v) = attr(attrs::TITLE) {
            contact.job_title = v.to_owned();
        }
        if let Some(v) = attr(attrs::OFFICE) {
            contact.office_location = v.to_owned();
        }
        if let Some(v) = attr(attrs::PHONE) {
            contact.phones.insert("BusinessPhone".into(), v.to_owned());
        }
        if let Some(v) = attr(attrs::HOME_PHONE) {
            contact.phones.insert("HomePhone".into(), v.to_owned());
        }
        if let Some(v) = attr(attrs::MOBILE) {
            contact.phones.insert("MobilePhone".into(), v.to_owned());
        }
        if let Some(v) = attr(attrs::FAX) {
            contact.phones.insert("BusinessFax".into(), v.to_owned());
        }
        // `ContactSchema.WorkAddressCity` and the rest of the directory's business address.
        let mut business = contact.addresses.remove("Business").unwrap_or_default();
        if let Some(v) = attr(attrs::STREET) {
            business.street = v.to_owned();
        }
        if let Some(v) = attr(attrs::CITY) {
            business.city = v.to_owned();
        }
        if let Some(v) = attr(attrs::STATE) {
            business.state = v.to_owned();
        }
        if let Some(v) = attr(attrs::POSTAL_CODE) {
            business.postal_code = v.to_owned();
        }
        if let Some(v) = attr(attrs::COUNTRY) {
            business.country = v.to_owned();
        }
        if !business.is_empty() {
            contact.addresses.insert("Business".into(), business);
        }
    }
    let display = display_of(candidate);
    contact.display_name = display.clone();
    contact.emails.clear();
    contact.emails.insert("EmailAddress1".into(), candidate.address.clone());

    let mut extra = Map::new();
    extra.insert("PersonType".into(), json!(PERSON_TYPE));
    extra.insert("RelevanceScore".into(), json!(score));
    extra.insert("PartnerNetworkId".into(), json!(PARTNER_NETWORK));
    extra.insert("Email1AddrType".into(), json!("SMTP"));
    if let Some(person) = &candidate.directory {
        if !person.alias.is_empty() {
            extra.insert("Account".into(), json!(person.alias));
        }
        // `RecipientCachePopulator.SetContactProperties`: a person linked to the GAL carries the link id and
        // state; the GAL Contacts folder itself is not written.
        extra.insert("GALLinkID".into(), json!(gallink_id(&candidate.address)));
        extra.insert("GALLinkState".into(), json!("Linked"));
        extra.insert("TransmittableDisplayName".into(), json!(display));
        extra.insert("SendRichInfo".into(), json!(true));
    }
    // `ContactSchema.PersonId`, a smart property over `PidTagConversationIndex` (`PersonIdProperty`): a
    // deterministic id keeps the persona id stable across passes and across rebuilds of the entry.
    let person = person_id(&candidate.address);
    extra.insert("ConversationIndex".into(), json!(BASE64.encode(conversation_index(&person))));
    extra.insert("ConversationIndexTracking".into(), json!(true));
    contact.extra = extra;
    contact
}

fn display_of(candidate: &Candidate) -> String {
    if let Some(display) = candidate.directory.as_ref().map(|p| p.display_name.trim()).filter(|d| !d.is_empty()) {
        return display.to_owned();
    }
    if let Some(display) = candidate.display.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        return display.to_owned();
    }
    if let Some(seed) = &candidate.seed {
        let display = seed.display();
        if !display.is_empty() {
            return display;
        }
    }
    candidate.address.clone()
}

/// `PersonIdProperty.PersonIdToConversationIndex`: 22 bytes, `1` at byte 0 and the 16 `PersonId` bytes at offset
/// 6. Exchange's id comes from the person; exmail derives a stable one from the lower-case address.
fn conversation_index(person: &[u8; 16]) -> [u8; 22] {
    let mut index = [0u8; 22];
    index[0] = 1;
    index[6..].copy_from_slice(person);
    index
}

fn person_id(address: &str) -> [u8; 16] {
    *uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, format!("exmail.person:{address}").as_bytes()).as_bytes()
}

fn gallink_id(address: &str) -> String {
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, format!("exmail.gallink:{address}").as_bytes()).to_string()
}

/// Reads the folder's `IPM.Contact` entries, keyed by lower-case `EmailAddress1`. Duplicate entries for one
/// address (and contacts without an address) are purged, keeping the most recently modified one
/// (`RecipientCacheContactWriter` keeps the most recently modified of two same-address entries).
async fn read_recipient_cache(store: &Store, account_id: i64, folder_id: i64) -> crate::Result<(HashMap<String, Item>, Stats)> {
    let mut stats = Stats::default();
    let mut by_address: HashMap<String, Vec<Item>> = HashMap::new();
    let mut invalid: Vec<Item> = Vec::new();
    let mut after_uid = 0;
    loop {
        let page = store.items_page(account_id, folder_id, after_uid, 500).await?;
        let Some(last) = page.last() else { break };
        after_uid = last.uid;
        for item in page {
            // `RecipientCacheReader.GetItemQuery`: `ItemClass == "IPM.Contact"`.
            if !item.item_class.eq_ignore_ascii_case(ex_pim::CLASS_CONTACT) {
                continue;
            }
            match email_of(&item.props) {
                Some(address) => by_address.entry(address.to_ascii_lowercase()).or_default().push(item),
                None => invalid.push(item),
            }
        }
    }
    for items in invalid {
        store.purge_item(account_id, items.id).await?;
        stats.deleted += 1;
    }
    let mut current = HashMap::with_capacity(by_address.len());
    for (address, mut items) in by_address {
        items.sort_by(|a, b| b.modseq.cmp(&a.modseq).then_with(|| b.id.cmp(&a.id)));
        let keep = items.remove(0);
        for duplicate in items {
            store.purge_item(account_id, duplicate.id).await?;
            stats.deleted += 1;
        }
        current.insert(address, keep);
    }
    Ok((current, stats))
}

/// The contact's `EmailAddress1` (`ContactSchema.Email1EmailAddress`; MAPI-created entries may carry the bare
/// property instead of the typed contact map).
fn email_of(props: &Value) -> Option<&str> {
    props
        .get("emails")
        .and_then(|e| e.get("EmailAddress1"))
        .and_then(Value::as_str)
        .or_else(|| props.get("Email1EmailAddress").and_then(Value::as_str))
        .map(str::trim)
        .filter(|e| !e.is_empty())
}
