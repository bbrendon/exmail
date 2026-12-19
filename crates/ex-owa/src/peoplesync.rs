//! `SyncPeople` of OWA's `service.svc`: the people synchronisation of the offline `SyncManager` (`Microsoft.Owa.Core.Sync.js`,
//! `SyncPeopleModule` / `SyncPeopleAction`: `MaxChangesReturned` 50, `MaxPersonas` 5000, the culture's `headerSeekToValues` as
//! `JumpHeaderValues`).
//!
//! The state is `SR1,<query sync in progress>,<next PersonId>,<hash of the folder ids>` and per contact
//! folder its `StoreObjectId` and its ICS state. A first sync walks the persons of every contact and list of the contact folders
//! (`AllContactsCursor`, sorted by `PersonId`) `MaxChangesReturned` persons at a time, then the ICS states taken before it report
//! what changed. Exchange's ICS state is the store's; here it is the folder's change cursors (`Store::changes_after`) plus the
//! `PersonId` of each contact whose id is not the one exmail derives from the item: a tombstone carries no properties, and the
//! deleted person must still be named (Exchange's conversation ICS names it by its `ConversationId`). A contact whose `PersonId`
//! changed (link, unlink) reports its old person too. The lab's answers (envelope, faults, sort keys, state shape) are in the
//! module tests.
//! Not covered: contacts in folders that are not contact folders (`AllContacts` reads them, and Exchange reports their persons as
//! deleted).

use crate::actions::Answer;
use crate::{Req, persona, service, sortkey};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_ews::EwsIds;
use ex_rules::ids::{MailboxIdentity, fid_for_folder_row};
use ex_store::{Account, ChangeCursor, Folder, FolderRole, Item};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};

/// `SyncStateInfo.VersionPrefix` of `SyncPeople`.
const PREFIX: &str = "SR1";
/// The fields before the folder pairs (`SyncStatesStartIndex`).
const START: usize = 4;
/// A state longer than this is not one we wrote: read as no state (a full sync).
const MAX_STATE_LEN: usize = 8 << 20;
/// Most persons one call answers whatever `MaxChangesReturned` says (the client asks for 50).
const MAX_CHANGES_CAP: i64 = 5000;
/// Most contacts whose `PersonId` one folder's ICS state remembers.
const MAX_PERSONS: usize = 50_000;
/// `StoreObjectType.ContactsFolder`, the type byte of a contact folder's `StoreObjectId`.
const CONTACTS_FOLDER_TYPE: u8 = 3;
const ICS_VERSION: u8 = 1;

const CORRUPT_BASE64: &str = "Data is corrupt., Invalid Base64 string.";
const CORRUPT_ID: &str = "Data is corrupt., The format of the serialized ID is not valid. This serialized ID may belong to another other provider.";

fn header() -> Value {
    json!({"ServerVersionInfo": service::server_version_info()})
}

/// `SyncPeopleResponseMessage(code, exception)`: the members a failed command still writes (lab).
fn error(code: &str, text: &str) -> Answer {
    Answer::Json(json!({"Header": header(), "Body": {"MessageText": text, "ResponseCode": code, "ResponseClass": "Error",
        "IncludesLastItemInRange": false, "SortKeyVersion": null, "SyncState": null}}))
}

fn invalid_state() -> Answer {
    error("ErrorInvalidSyncStateData", "Synchronization state data is corrupt or otherwise invalid.")
}

/// A `GrayException` (an `IndexOutOfRangeException` of a state with too few fields): the unmapped `LocalizedException` (lab text).
fn internal_error() -> Answer {
    error("ErrorInternalServerError", "An internal server error occurred. The operation failed., ")
}

fn deserialize_fault() -> Answer {
    Answer::Fault("OwaSerializationException", "Cannot deserialize object of type SyncPeopleJsonRequest")
}

/// .NET's x64 `String.GetHashCode` (`myContactsHash` XORs it over the folder ids).
fn dotnet_hash(s: &str) -> i32 {
    let (mut h1, mut h2) = (5381u32, 5381u32);
    let units: Vec<u16> = s.encode_utf16().collect();
    let mut i = 0;
    while i < units.len() {
        h1 = (h1 << 5).wrapping_add(h1) ^ u32::from(units[i]);
        if i + 1 >= units.len() {
            break;
        }
        h2 = (h2 << 5).wrapping_add(h2) ^ u32::from(units[i + 1]);
        i += 2;
    }
    h1.wrapping_add(h2.wrapping_mul(1_566_083_941)) as i32
}

/// `bool.TryParse`.
fn dotnet_bool(s: &str) -> Option<bool> {
    match s.trim_matches(|c: char| c.is_whitespace() || c == '\0').to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The ICS state of one folder: where its change and removal listings resume, and the `PersonId` of every contact of the folder
/// that does not carry the one derived from its item id.
#[derive(Clone)]
struct Ics {
    changed: ChangeCursor,
    removed: ChangeCursor,
    persons: BTreeMap<i64, [u8; 16]>,
}

impl Ics {
    fn from_start(since: i64) -> Self {
        Ics { changed: ChangeCursor::before(since), removed: ChangeCursor::before(since), persons: BTreeMap::new() }
    }

    fn encode(&self) -> String {
        let mut b = Vec::with_capacity(37 + self.persons.len() * 24);
        b.push(ICS_VERSION);
        for v in [self.changed.modseq, self.changed.id, self.removed.modseq, self.removed.id] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&u32::try_from(self.persons.len()).unwrap_or(u32::MAX).to_le_bytes());
        for (id, p) in &self.persons {
            b.extend_from_slice(&id.to_le_bytes());
            b.extend_from_slice(p);
        }
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let _ = gz.write_all(&b);
        B64.encode(gz.finish().unwrap_or_default())
    }

    fn decode(s: &str) -> Option<Self> {
        let z = B64.decode(s).ok()?;
        let mut b = Vec::new();
        flate2::read::GzDecoder::new(&z[..]).take((MAX_PERSONS * 24 + 64) as u64).read_to_end(&mut b).ok()?;
        let i64_at = |at: usize| Some(i64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?));
        if b.first() != Some(&ICS_VERSION) {
            return None;
        }
        let changed = ChangeCursor { modseq: i64_at(1)?, id: i64_at(9)? };
        let removed = ChangeCursor { modseq: i64_at(17)?, id: i64_at(25)? };
        let n = u32::from_le_bytes(b.get(33..37)?.try_into().ok()?) as usize;
        if n > MAX_PERSONS || b.len() != 37 + n * 24 {
            return None;
        }
        let mut persons = BTreeMap::new();
        for k in 0..n {
            let at = 37 + k * 24;
            persons.insert(i64_at(at)?, b.get(at + 8..at + 24)?.try_into().ok()?);
        }
        Some(Ics { changed, removed, persons })
    }
}

/// `SyncStatePerFolder`.
struct FolderState {
    folder: Folder,
    /// `StoreObjectId.ToBase64String()`.
    sid: String,
    /// `IcsSyncState`; `None` for a folder that came after the first sync (written as the empty string).
    ics: Option<Ics>,
}

/// One row of `AllContactsCursor`: a contact or list and its `PersonId`; `folder` is its folder's index among the synced folders
/// (`None`: a folder the cursor reads but the sync does not, whose contacts make no persona).
struct Row {
    person: [u8; 16],
    item: Item,
    folder: Option<usize>,
}

/// `ObjectClass.IsContactsFolder` (`IPF.Contact` or a class below it) or the group replica cache (`ShouldEnumerateFolder`).
fn is_contacts_folder(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c == "ipf.contact" || c.starts_with("ipf.contact.") || c == "ipf.contacts.groupreplicacache"
}

/// Whether `f` or a folder above it is `hit`.
fn within(all: &[Folder], f: &Folder, hit: impl Fn(&Folder) -> bool) -> bool {
    let mut cur = Some(f);
    for _ in 0..64 {
        match cur {
            Some(x) if hit(x) => return true,
            Some(x) => cur = x.parent_id.and_then(|p| all.iter().find(|y| y.id == p)),
            None => return false,
        }
    }
    true
}

/// `new ContactFoldersEnumerator(session, SkipDeletedFolders)`: every contact folder of the mailbox (hidden ones too) that is not
/// in Deleted Items.
fn contact_folders(all: &[Folder]) -> Vec<Folder> {
    all.iter().filter(|f| is_contacts_folder(&f.folder_class) && !within(all, f, |x| x.role.0 == Some(FolderRole::DeletedItems))).cloned().collect()
}

/// The folders whose contacts and lists `AllContactsCursor` reads: the `AllContacts` search folder holds the `IPM.Contact` and
/// `IPM.DistList` items below the root except those directly in one of `AllContactsFolderValidation.ExcludedFolders` (Conflicts,
/// Deleted Items, Drafts, Inbox, Junk E-mail, Local Failures, Outbox, Sent Items, Server Failures, Sync Issues, Document Sync
/// Issues, ExternalContacts). Of those only ExternalContacts is a contact folder; a contact folder below Deleted Items is read.
/// Contacts in folders of other classes are not looked for, nor the Recoverable Items tree.
fn cursor_folders(all: &[Folder]) -> Vec<Folder> {
    all.iter()
        .filter(|f| is_contacts_folder(&f.folder_class) && f.special.as_deref() != Some("externalcontacts") && !within(all, f, |x| x.special.as_deref() == Some("recoverableitems")))
        .cloned()
        .collect()
}

/// The parsed request.
struct Request {
    state: String,
    max_changes: i64,
    max_personas: i64,
    jump_headers: Option<Vec<Value>>,
}

fn request(req: &Value) -> Result<Request, Answer> {
    let Some(q) = req.get("Body").filter(|b| b.is_object()) else {
        return Err(Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object."));
    };
    let int = |v: &Value| v.as_i64().filter(|n| i32::try_from(*n).is_ok());
    // `DataMember(Name = "MaxChangesReturned", IsRequired = true)`; the others are optional.
    let max_changes = int(&q["MaxChangesReturned"]).ok_or_else(deserialize_fault)?;
    let max_personas = match &q["MaxPersonas"] {
        Value::Null => 0,
        v => int(v).ok_or_else(deserialize_fault)?,
    };
    let state = match &q["SyncState"] {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        _ => return Err(deserialize_fault()),
    };
    let jump_headers = match &q["JumpHeaderValues"] {
        Value::Null => None,
        Value::Array(a) if a.iter().all(|v| v.is_null() || v.is_string()) => Some(a.clone()),
        _ => return Err(deserialize_fault()),
    };
    Ok(Request { state, max_changes, max_personas, jump_headers })
}

/// What `SplitSyncStates` read from the client's state.
struct Split {
    query_in_progress: bool,
    last_person: Option<Vec<u8>>,
    hash: i32,
    /// (`StoreObjectId` bytes, ICS state text) of each folder.
    folders: Vec<(Vec<u8>, String)>,
}

/// `SplitSyncStates`: `None` is no state (empty, or of another format: a full sync). The faults come in the order Exchange meets them.
fn split(state: &str) -> Result<Option<Split>, Answer> {
    if state.is_empty() || state.len() > MAX_STATE_LEN {
        return Ok(None);
    }
    let a: Vec<&str> = state.split(',').collect();
    if a[0] != PREFIX {
        return Ok(None);
    }
    let field = |i: usize| a.get(i).copied().ok_or_else(internal_error);
    let query_in_progress = dotnet_bool(field(1)?).ok_or_else(invalid_state)?;
    let person = field(2)?;
    let last_person = if person.is_empty() { None } else { Some(B64.decode(person).map_err(|_| error("ErrorCorruptData", CORRUPT_BASE64))?) };
    let hash = field(3)?;
    // `int.TryParse` leaves 0 behind when it fails.
    let hash = if hash.is_empty() { 0 } else { hash.trim().parse::<i32>().unwrap_or(0) };
    if !(a.len() - START).is_multiple_of(2) {
        return Err(invalid_state());
    }
    let mut folders = Vec::with_capacity((a.len() - START) / 2);
    for pair in a[START..].chunks(2) {
        // `StoreObjectIdDeserializer.Deserialize`: a length byte, the entry id, the object type.
        let b = B64.decode(pair[0]).map_err(|_| error("ErrorCorruptData", CORRUPT_BASE64))?;
        if b.len() < 3 || usize::from(b[0]) + 2 != b.len() {
            return Err(error("ErrorCorruptData", CORRUPT_ID));
        }
        folders.push((b, pair[1].to_owned()));
    }
    Ok(Some(Split { query_in_progress, last_person, hash, folders }))
}

/// The sync of one request: `SyncPersonaContactsBase`'s fields.
struct Sync<'a> {
    r: &'a Req,
    acct: &'a Account,
    ids: &'a EwsIds,
    builder: persona::SyncPersonas<'a>,
    folders: Vec<FolderState>,
    rows: Vec<Row>,
    max: i64,
    size: i64,
    processed: HashSet<[u8; 16]>,
    people: Vec<Value>,
    deleted: Vec<Value>,
}

impl Sync<'_> {
    /// The rows of one person (the cursor is sorted by `PersonId`).
    fn rows_of(&self, person: &[u8; 16]) -> std::ops::Range<usize> {
        let start = self.rows.partition_point(|r| r.person < *person);
        let end = start + self.rows[start..].iter().take_while(|r| r.person == *person).count();
        start..end
    }

    /// `AddPerson`: a person answered once; without contacts in the synced folders it is a deleted person.
    async fn add_person(&mut self, person: [u8; 16]) {
        if !self.processed.insert(person) {
            return;
        }
        let range = self.rows_of(&person);
        let items: Vec<(Item, Folder)> = self.rows[range].iter().filter_map(|r| Some((r.item.clone(), self.folders[r.folder?].folder.clone()))).collect();
        let persona = if items.is_empty() { None } else { self.builder.persona(&self.r.state, self.acct, items).await };
        match persona {
            Some(mut p) => {
                add_culture_data(&mut p);
                self.people.push(p);
            }
            None => self.deleted.push(json!({"Id": self.ids.persona(&person)})),
        }
        self.size += 1;
    }

    /// `DoQuerySync`: the persons from `last_person` on, until `MaxChangesReturned` are answered. Returns the next person (`None`:
    /// the walk is done).
    async fn query_sync(&mut self, last_person: Option<&[u8]>) -> Option<[u8; 16]> {
        let mut at = 0;
        if let Some(lp) = last_person {
            // `SeekToCondition(GreaterThanOrEqual)`; when no row is at or after it, `SeekToOffset(0)`: every contact again.
            at = self.rows.iter().position(|r| r.person.as_slice() >= lp).unwrap_or(0);
        }
        while at < self.rows.len() && self.size < self.max {
            let person = self.rows[at].person;
            let range = self.rows_of(&person);
            at = range.end.max(at + 1);
            self.add_person(person).await;
        }
        self.rows.get(at).map(|r| r.person)
    }

    /// `DoIcsSync`: the changes of each folder after its ICS state, `MaxChangesReturned` persons in all. Returns
    /// `IncludesLastItemInRange`.
    async fn ics_sync(&mut self) -> bool {
        let mut includes_last = true;
        for fi in 0..self.folders.len() {
            if self.size >= self.max {
                includes_last = false;
                break;
            }
            let folder_id = self.folders[fi].folder.id;
            let mut ics = self.folders[fi].ics.clone().unwrap_or_else(|| Ics::from_start(0));
            let known_until = ics.changed.modseq;
            let mut more = true;
            while more && self.size < self.max {
                let budget = self.max - self.size;
                let Ok(page) = self.r.state.store.changes_after(self.acct.id, folder_id, Some(ics.changed), Some(ics.removed), budget).await else {
                    more = false;
                    break;
                };
                let fetched = page.changed.len() + page.removed.len();
                let full = page.changed.len() as i64 >= budget || page.removed.len() as i64 >= budget;
                // `GetNewOperations(maxChanges)`: the first `budget` changes in change-number order.
                let mut entries: Vec<(i64, i64, Option<Item>)> = page.changed.into_iter().map(|i| (i.modseq, i.id, Some(i))).collect();
                entries.extend(page.removed.into_iter().map(|t| (t.modseq, t.item_id, None)));
                entries.sort_by_key(|e| (e.0, e.1, e.2.is_none()));
                let take = usize::try_from(budget).unwrap_or(0).min(entries.len());
                for (modseq, id, item) in entries.drain(..take) {
                    match item {
                        Some(item) => {
                            ics.changed = ChangeCursor { modseq, id };
                            if !persona::is_person_item_class(&item.item_class) {
                                continue;
                            }
                            let person = persona::person_of_item(&item, self.ids);
                            let derived = self.ids.person_of_item(id);
                            let old = if person == derived {
                                ics.persons.remove(&id)
                            } else {
                                // A contact the client knew under its derived id that now carries another (`LinkPersonas`): the
                                // derived person is gone. A contact made after the state was taken was never known.
                                ics.persons.insert(id, person).or((item.created_modseq <= known_until).then_some(derived))
                            };
                            if ics.persons.len() > MAX_PERSONS {
                                ics.persons.remove(&id);
                            }
                            if let Some(old) = old.filter(|o| *o != person) {
                                self.add_person(old).await;
                            }
                            self.add_person(person).await;
                        }
                        None => {
                            ics.removed = ChangeCursor { modseq, id };
                            let person = ics.persons.remove(&id).unwrap_or_else(|| self.ids.person_of_item(id));
                            self.add_person(person).await;
                        }
                    }
                }
                more = take < fetched || full;
                if fetched == 0 {
                    more = false;
                }
            }
            self.folders[fi].ics = Some(ics);
            if more {
                includes_last = false;
            }
        }
        includes_last
    }
}

/// `Persona.LoadCultureBasedData`: the sort keys and the list headers of the sync's persona shape.
fn add_culture_data(p: &mut Value) {
    let Some(o) = p.as_object_mut() else { return };
    let text = |o: &Map<String, Value>, k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
    for (key, from) in [
        ("DisplayNameFirstLastSortKey", "DisplayNameFirstLast"),
        ("DisplayNameLastFirstSortKey", "DisplayNameLastFirst"),
        ("CompanyNameSortKey", "CompanyName"),
        ("HomeCitySortKey", "HomeCity"),
        ("WorkCitySortKey", "WorkCity"),
    ] {
        // `ComputeSortKey(null)` is null, which the data contract leaves out.
        if let Some(v) = text(o, from) {
            o.insert(key.into(), json!(sortkey::sort_key(&v)));
        }
    }
    for (key, from) in [("DisplayNameFirstLastHeader", "DisplayNameFirstLast"), ("DisplayNameLastFirstHeader", "DisplayNameLastFirst")] {
        let v = text(o, from).unwrap_or_default();
        o.insert(key.into(), json!(sortkey::header(&v)));
    }
}

pub async fn sync_people(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(run(r, acct, req)).await
}

#[allow(clippy::too_many_lines)]
async fn run(r: &Req, acct: &Account, req: &Value) -> Answer {
    let q = match request(req) {
        Ok(q) => q,
        Err(a) => return a,
    };
    let store = &r.state.store;
    let ids = EwsIds::new(acct);
    // The ICS catch-up point is read before the rows: a change in between is answered twice at worst, never lost.
    let Ok(now_modseq) = store.modseq(acct.id).await else { return internal_error() };
    let all = store.folders_all(acct.id).await.unwrap_or_default();
    let identity = MailboxIdentity::new(acct.id, &acct.primary_address, &acct.display_name, &r.state.config.hostname);
    let current: Vec<(Folder, Vec<u8>)> = contact_folders(&all)
        .into_iter()
        .map(|f| {
            let mut b = vec![46];
            b.extend_from_slice(&identity.folder_entry_id(fid_for_folder_row(f.id)));
            b.push(CONTACTS_FOLDER_TYPE);
            (f, b)
        })
        .collect();

    // `AllContactsCursor`: the contacts and lists, sorted by `PersonId` (`ItemSchema.ConversationId`).
    let mut rows: Vec<Row> = Vec::new();
    for f in cursor_folders(&all) {
        let synced = current.iter().position(|(c, _)| c.id == f.id);
        for item in store.items(acct.id, f.id).await.unwrap_or_default() {
            if persona::is_person_item_class(&item.item_class) {
                rows.push(Row { person: persona::person_of_item(&item, &ids), item, folder: synced });
            }
        }
    }
    rows.sort_by_key(|r| (r.person, r.item.id));

    // `Execute`: a first sync of more contacts than the client takes fails before anything else.
    if q.state.is_empty() && q.max_personas > 0 && rows.len() as i64 > q.max_personas {
        tracing::debug!(user = %acct.primary_address, rows = rows.len(), "SyncPeople: too many contacts");
        return error("ErrorTooManyContactsException", "Too many contacts to sync.");
    }
    let split = match split(&q.state) {
        Ok(s) => s,
        Err(a) => return a,
    };
    let mut ics_of: Vec<(Vec<u8>, String)> = Vec::new();
    let (mut query_in_progress, mut last_person, old_hash) = match &split {
        Some(s) => {
            ics_of.clone_from(&s.folders);
            (s.query_in_progress, s.last_person.clone(), s.hash)
        }
        None => (true, None, 0),
    };

    // `PopulateFolderListAndCheckIfChanged`: a folder of the state that is gone needs a full sync; another set of folders restarts
    // the query sync.
    let mut folders: Vec<FolderState> = Vec::with_capacity(current.len());
    let mut hash = 0i32;
    for (f, b) in &current {
        let sid = B64.encode(b);
        hash ^= dotnet_hash(&sid);
        let ics = match ics_of.iter().position(|(x, _)| x == b) {
            Some(i) => {
                let (_, text) = ics_of.remove(i);
                // Remove every other copy of the folder (a dictionary keeps the last).
                ics_of.retain(|(x, _)| x != b);
                if text.is_empty() {
                    None
                } else {
                    match Ics::decode(&text) {
                        Some(ics) => Some(ics),
                        None => return invalid_state(),
                    }
                }
            }
            None => None,
        };
        folders.push(FolderState { folder: f.clone(), sid, ics });
    }
    if !ics_of.is_empty() {
        return error("ErrorFullSyncRequiredException", "Server-side changes requires a full resync of the client.");
    }
    if hash != old_hash {
        last_person = None;
        query_in_progress = true;
    }
    // `GetIcsCatchUpStates`: a first sync starts every folder's ICS at the current change number, knowing its contacts' persons.
    if split.is_none() {
        query_in_progress = true;
        for fs in &mut folders {
            let mut ics = Ics::from_start(now_modseq);
            for row in rows.iter().filter(|r| r.item.folder_id == fs.folder.id) {
                if row.person != ids.person_of_item(row.item.id) && ics.persons.len() < MAX_PERSONS {
                    ics.persons.insert(row.item.id, row.person);
                }
            }
            fs.ics = Some(ics);
        }
    }

    let max = q.max_changes.min(MAX_CHANGES_CAP);
    let builder = persona::SyncPersonas::new(&r.state, acct, &ids).await;
    let mut sync = Sync { r, acct, ids: &ids, builder, folders, rows, max, size: 0, processed: HashSet::new(), people: Vec::new(), deleted: Vec::new() };
    let mut includes_last = false;
    let mut next_person: Option<Vec<u8>> = last_person;
    if query_in_progress {
        next_person = Box::pin(sync.query_sync(next_person.as_deref())).await.map(|p| p.to_vec());
        if next_person.is_none() {
            query_in_progress = false;
            includes_last = true;
        }
    }
    if !query_in_progress {
        includes_last = Box::pin(sync.ics_sync()).await;
    }

    // `JoinSyncStates`.
    let mut parts: Vec<String> = vec![
        PREFIX.into(),
        if query_in_progress { "True" } else { "False" }.into(),
        next_person.as_deref().map(|p| B64.encode(p)).unwrap_or_default(),
        hash.to_string(),
    ];
    for fs in &sync.folders {
        parts.push(fs.sid.clone());
        parts.push(fs.ics.as_ref().map(Ics::encode).unwrap_or_default());
    }
    let mut body = json!({
        "ResponseCode": "NoError", "ResponseClass": "Success", "SyncState": parts.join(","), "People": sync.people,
        "DeletedPeople": sync.deleted, "IncludesLastItemInRange": includes_last, "SortKeyVersion": sortkey::SORT_KEY_VERSION,
    });
    // `GetJumpHeaderSortKeys`: only when the request has jump headers.
    if let Some(h) = &q.jump_headers {
        body["JumpHeaderSortKeys"] = Value::Array(h.iter().map(|v| v.as_str().map_or(Value::Null, |s| json!(sortkey::sort_key(s)))).collect());
    }
    tracing::debug!(user = %acct.primary_address, people = body["People"].as_array().map_or(0, Vec::len), deleted = body["DeletedPeople"].as_array().map_or(0, Vec::len), includes_last, "SyncPeople");
    Answer::Json(json!({"Header": header(), "Body": body}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_hash_is_the_lab_value() {
        // Lab `SyncPeople` of reatest2: nine contact folders, `myContactsHash` 671641665.
        let ids = [
            "LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAAEOAAAD",
            "LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAHBrAAAD",
            "LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAHBsAAAD",
            "LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAHBzAAAD",
            "LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAAEnAAAD",
            "LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAHByAAAD",
            "LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAHB0AAAD",
            "LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAAEkAAAD",
            "LgAAAACNuqEEy6CuR4CCPsjkQjfbAQDYw6asvqsrS7HACX8t0trcAAAAAAEdAAAD",
        ];
        assert_eq!(ids.iter().fold(0, |h, s| h ^ dotnet_hash(s)), 671_641_665);
    }

    #[test]
    fn ics_state_round_trips_and_rejects_garbage() {
        let mut ics = Ics::from_start(42);
        ics.persons.insert(7, [9; 16]);
        ics.changed = ChangeCursor { modseq: 50, id: 7 };
        let back = Ics::decode(&ics.encode()).unwrap();
        assert_eq!((back.changed, back.removed, back.persons), (ics.changed, ics.removed, ics.persons));
        assert!(Ics::decode("H4sIAAAAAAAA").is_none());
        assert!(Ics::decode("@@").is_none());
        assert!(Ics::decode(&B64.encode(b"plain")).is_none());
    }

    #[test]
    fn split_reports_faults_in_exchange_order() {
        let code = |s: &str| match split(s) {
            Err(Answer::Json(v)) => v["Body"]["ResponseCode"].as_str().unwrap().to_owned(),
            Ok(None) => "full".into(),
            Ok(Some(_)) => "ok".into(),
            _ => "other".into(),
        };
        assert_eq!(code(""), "full");
        assert_eq!(code("XX1,True,,0"), "full");
        assert_eq!(code("SR1"), "ErrorInternalServerError");
        assert_eq!(code("SR1,maybe"), "ErrorInvalidSyncStateData");
        assert_eq!(code("SR1,True"), "ErrorInternalServerError");
        assert_eq!(code("SR1,True,"), "ErrorInternalServerError");
        assert_eq!(code("SR1,True,,"), "ok");
        assert_eq!(code("SR1,True,@@@,0"), "ErrorCorruptData");
        assert_eq!(code("SR1,True,,zz"), "ok");
        assert_eq!(code("SR1,True,,0,abc"), "ErrorInvalidSyncStateData");
        assert_eq!(code("SR1,True,,0,AAAA,"), "ErrorCorruptData");
        assert_eq!(code(" sr1,True,,0"), "full");
        assert_eq!(code("SR1, true ,,0"), "ok");
    }
}
