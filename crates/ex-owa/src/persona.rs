//! The People module's persona actions on the mailbox's own contacts: `CreatePersona`, `UpdatePersona`, `UpdatePersonas`,
//! `DeletePersona`, `DeletePersonas`, `GetPersona`, `FindPeople`, `GetPersonaSuggestions`, `GetNotesForPersona`/`GetPersonaNotes`,
//! `LinkPersonas` and `UnlinkPersona`.
//!
//! A persona
//! is every contact that carries the same `PersonId` (stored in `PidTagConversationIndex`, `PersonIdProperty`); linking merges
//! two personas and unlinking splits one contact off. The data shapes and the faults were recorded on the lab
//! (analysis/live/owa-persona-*.txt). Contacts are stored like EWS `CreateItem` does (`ex_pim::Contact` in `item.props`).
//! Not covered: PDL members, GAL-link properties and suggestions.

use crate::service;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::{DateTime, Utc};
use ex_ews::EwsIds;
use ex_http::AppState;
use ex_pim::{Body, Contact, PostalAddress};
use ex_store::{Account, Folder, FolderRole, Item, NewItem};
use serde_json::{Map, Value, json};

/// The class of the items a persona stands for.
const CONTACT_CLASS: &str = "IPM.Contact";
const DIST_LIST_CLASS: &str = "IPM.DistList";
/// The store key of `DefaultFolderType.FromFavoriteSenders` (63), the folder BrowsePeopleInMailFolder serves (`special`).
const FROM_FAVORITE_SENDERS: &str = "fromfavoritesenders";
/// The store key of `DefaultFolderType.RecipientCache` (48), where BrowsePeopleInMailFolder reads its personas.
const RECIPIENT_CACHE: &str = "recipientcache";
const MAX_PERSONAS: usize = 50;
const MAX_PAGE: usize = 1000;
/// The rows of a search whose paging names no `MaxEntriesReturned`.
const SEARCH_ROWS_DEFAULT: usize = 20;
const NOT_FOUND: &str = "The specified object was not found in the store., Item not found.";
/// `ContactLinkingUtils.MaximumNumberOfContactsPerPerson` (the app setting's default).
const MAX_CONTACTS_PER_PERSON: usize = 50;

// The properties contact linking keeps on a contact. Exchange stores them as named properties of PSETID_Address:
// `InternalSchema.Linked` (0x80E0), `LinkRejectHistoryRaw` (0x80E5) and `UserApprovedLink` (0x80EB), plus the
// `PersonId`, which is a smart property over `PidTagConversationIndex` (`PersonIdProperty`).
const LINKED: &str = "Linked";
const LINK_REJECT_HISTORY: &str = "LinkRejectHistory";
const USER_APPROVED_LINK: &str = "UserApprovedLink";
const CONVERSATION_INDEX: &str = "ConversationIndex";
const CONVERSATION_INDEX_TRACKING: &str = "ConversationIndexTracking";

/// `PersonIdProperty.PersonIdToConversationIndex`: 22 bytes, `1` at byte 0 and the 16 `PersonId` bytes at offset 6.
fn person_to_conversation_index(person: &[u8; 16]) -> [u8; 22] {
    let mut b = [0u8; 22];
    b[0] = 1;
    b[6..].copy_from_slice(person);
    b
}

/// `PersonIdProperty.ConversationIndexToPersonId`: the 16 bytes at offset 6 of a conversation index of at least 22 bytes.
fn person_of_conversation_index(bytes: &[u8]) -> Option<[u8; 16]> {
    (bytes.len() >= 22).then(|| bytes[6..22].try_into().ok()).flatten()
}

/// The stored `PersonId` of a contact (`ContactSchema.PersonId`), `None` when it has no conversation index.
fn stored_person(props: &Value) -> Option<[u8; 16]> {
    let raw = B64.decode(props.get(CONVERSATION_INDEX)?.as_str()?).ok()?;
    person_of_conversation_index(&raw)
}

/// The `PersonId` of a contact item: the stored one, else the id exmail derives from the item id (which is what a
/// contact made by another front end without a `ConversationIndex` has; its value is not observable except through the
/// persona id).
fn person_of_props(props: &Value, ids: &EwsIds, item_id: i64) -> [u8; 16] {
    stored_person(props).unwrap_or_else(|| ids.person_of_item(item_id))
}

/// `PersonIdProperty.InternalSetValue`: writes `PidTagConversationIndex` and `PidTagConversationIndexTracking`.
fn set_person(props: &mut Value, person: &[u8; 16]) {
    if let Some(o) = props.as_object_mut() {
        o.insert(CONVERSATION_INDEX.into(), json!(B64.encode(person_to_conversation_index(person))));
        o.insert(CONVERSATION_INDEX_TRACKING.into(), json!(true));
    }
}

fn set_prop_bool(props: &mut Value, key: &str, value: bool) {
    if let Some(o) = props.as_object_mut() {
        o.insert(key.to_owned(), json!(value));
    }
}

/// `ContactSchema.LinkRejectHistory`: the `PersonId`s of the people a link with this contact was rejected for.
fn reject_history(props: &Value) -> Vec<[u8; 16]> {
    props
        .get(LINK_REJECT_HISTORY)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let raw = B64.decode(v.as_str()?).ok()?;
            raw.try_into().ok()
        })
        .collect()
}

/// `ContactInfoForLinking.SetLinkingProperties`: an empty history deletes the property.
fn set_reject_history(props: &mut Value, history: &[[u8; 16]]) {
    if let Some(o) = props.as_object_mut() {
        if history.is_empty() {
            o.remove(LINK_REJECT_HISTORY);
        } else {
            o.insert(LINK_REJECT_HISTORY.into(), json!(history.iter().map(|p| B64.encode(p)).collect::<Vec<_>>()));
        }
    }
}

fn new_person() -> [u8; 16] {
    // `PersonId.CreateNew`: the 16 bytes of a new GUID.
    *uuid::Uuid::new_v4().as_bytes()
}

/// An HTTP 500 fault of the JSON service (`JsonFaultResponse`).
pub struct Fault {
    pub code: &'static str,
    pub exception: &'static str,
    pub message: String,
    pub transient: bool,
}

pub(crate) fn fault_of(exception: &'static str, message: &str) -> Fault {
    fault(exception, message)
}

fn fault(exception: &'static str, message: impl Into<String>) -> Fault {
    Fault { code: "ErrorInternalServerError", exception, message: message.into(), transient: false }
}

/// What a persona action answers.
pub enum Out {
    Json(Value),
    Fault(Fault),
}

type R<T> = Result<T, Fault>;

/// The actions of this module.
pub fn handles(action: &str) -> bool {
    matches!(
        action,
        "CreatePersona" | "UpdatePersona" | "UpdatePersonas" | "DeletePersona" | "DeletePersonas" | "GetPersona" | "FindPeople" | "GetPersonaSuggestions" | "GetNotesForPersona" | "GetPersonaNotes" | "GetPersonalNotesForPersona"
            | "LinkPersonas" | "UnlinkPersona"
    )
}

pub async fn run(state: &AppState, acct: &Account, action: &str, req: &Value) -> Out {
    let r = match action {
        "CreatePersona" => create(state, acct, req).await,
        "UpdatePersona" => update_one(state, acct, req).await,
        "UpdatePersonas" => update_many(state, acct, req).await,
        "DeletePersona" => delete_one(state, acct, req).await,
        "DeletePersonas" => delete_many(state, acct, req).await,
        "GetPersona" => get_persona(state, acct, req).await,
        "FindPeople" => find_people(state, acct, req).await,
        "GetPersonaSuggestions" => get_suggestions(req),
        "GetPersonalNotesForPersona" => get_notes(state, acct, action, req).await.map(|v| json!({"Header": header(true), "Body": {"ResponseClass": "Success", "ResponseCode": "NoError", "PersonaWithNotes": v["PersonaWithNotes"]}})),
        "LinkPersonas" => link_personas(state, acct, req).await,
        "UnlinkPersona" => unlink_persona(state, acct, req).await,
        _ => get_notes(state, acct, action, req).await,
    };
    match r {
        Ok(v) => Out::Json(v),
        Err(f) => Out::Fault(f),
    }
}

// ------------------------------------------------------------------ requests

/// `OWAService`'s request wrapper: `{"request": <request or JsonRequest>}`; the body of a `JsonRequest` is its `Body`.
fn wrapped<'a>(req: &'a Value, wrapper: &str) -> R<&'a Value> {
    match req.get("request") {
        Some(r) if r.is_object() => Ok(r.get("Body").filter(|b| b.is_object()).unwrap_or(r)),
        _ => Err(fault("OwaSerializationException", format!("Cannot deserialize object of type {wrapper}"))),
    }
}

fn body_of(req: &Value) -> &Value {
    req.get("Body").filter(|b| b.is_object()).unwrap_or(req)
}

fn id_of(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        _ => v.get("Id").and_then(Value::as_str),
    }
}

fn header(ok: bool) -> Value {
    let _ = ok;
    json!({"ServerVersionInfo": service::server_version_info()})
}

// ------------------------------------------------------------------ property updates

/// One `PersonaPropertyUpdate`.
struct Update {
    /// The persona member name (`GivenNames`), whichever way the client wrote the `FieldURI`.
    name: String,
    old: Option<String>,
    new: Option<String>,
}

/// `PropertyUriEnum`: (member name, `XmlEnum` text) of every member (`Services.Core.Types.PropertyUriEnum`).
const PROPERTY_URIS: &str = include_str!("data/property_uris.tsv");

/// `PropertyUri.FieldURI` (the member name or its XML text) -> the persona member name; `Ok(None)` is a valid URI that is no persona
/// property. Anything else fails like the lab's deserializer.
fn persona_member(uri: &str) -> R<Option<String>> {
    for l in PROPERTY_URIS.lines() {
        let Some((member, xml)) = l.split_once('\t') else { continue };
        if member == uri || xml == uri {
            return Ok(xml.strip_prefix("persona:").map(str::to_owned));
        }
    }
    Err(fault("ArgumentException", format!("Invalid value '{uri}' for enum 'Microsoft.Exchange.Services.Core.Types.PropertyUriEnum'")))
}

fn updates_of(v: &Value) -> R<Vec<(Update, bool)>> {
    let mut out = Vec::new();
    for u in v.as_array().into_iter().flatten() {
        let uri = u.pointer("/Path/FieldURI").and_then(Value::as_str).unwrap_or_default();
        let member = persona_member(uri)?;
        let s = |k: &str| u.get(k).and_then(Value::as_str).map(str::to_owned);
        out.push((Update { name: member.clone().unwrap_or_default(), old: s("OldValue"), new: s("NewValue") }, member.is_some()));
    }
    Ok(out)
}

fn norm(s: Option<&str>) -> &str {
    s.unwrap_or("")
}

fn conflict(item: &Item) -> Fault {
    let ids = item.id.to_string();
    Fault {
        code: "ErrorInternalServerError",
        exception: "SaveConflictException",
        message: format!("Item could not be saved because conflicts were detected when saving. ItemId:{ids}SaveStatus: IrresolvableConflict\r\nPropertyConflicts:\r\n"),
        transient: true,
    }
}

/// Where a persona member of a contact lives.
enum Slot<'a> {
    Text(&'a mut String),
    Email(String),
    Phone(&'static str),
    Address(&'static str),
    Body,
    Favorite,
    None,
}

fn slot<'a>(c: &'a mut Contact, name: &str) -> Slot<'a> {
    match name {
        "DisplayNames" => Slot::Text(&mut c.display_name),
        "GivenNames" => Slot::Text(&mut c.given_name),
        "MiddleNames" => Slot::Text(&mut c.middle_name),
        "Surnames" => Slot::Text(&mut c.surname),
        "Nicknames" => Slot::Text(&mut c.nickname),
        "CompanyNames" => Slot::Text(&mut c.company_name),
        "Departments" => Slot::Text(&mut c.department),
        "Titles" => Slot::Text(&mut c.job_title),
        "OfficeLocations" => Slot::Text(&mut c.office_location),
        "BusinessHomePages" => Slot::Text(&mut c.web_page),
        "Emails1" => Slot::Email("EmailAddress1".into()),
        "Emails2" => Slot::Email("EmailAddress2".into()),
        "Emails3" => Slot::Email("EmailAddress3".into()),
        "BusinessPhoneNumbers" => Slot::Phone("BusinessPhone"),
        "HomePhones" => Slot::Phone("HomePhone"),
        "MobilePhones" => Slot::Phone("MobilePhone"),
        "BusinessAddresses" => Slot::Address("Business"),
        "HomeAddresses" => Slot::Address("Home"),
        "OtherAddresses" => Slot::Address("Other"),
        "Bodies" => Slot::Body,
        "IsFavorite" => Slot::Favorite,
        _ => Slot::None,
    }
}

/// `Split("$#$", 5)`: street, city, state, postal code, country; fewer than five parts is `IndexOutOfRangeException`.
fn address_parts(v: Option<&str>) -> R<[String; 5]> {
    let parts: Vec<&str> = norm(v).splitn(5, "$#$").collect();
    if parts.len() < 5 {
        return Err(fault("IndexOutOfRangeException", "Index was outside the bounds of the array."));
    }
    Ok(std::array::from_fn(|i| parts[i].trim().to_owned()))
}

fn address_of(a: Option<&PostalAddress>) -> [String; 5] {
    a.map_or_else(Default::default, |a| [a.street.clone(), a.city.clone(), a.state.clone(), a.postal_code.clone(), a.country.clone()])
}

/// Applies the updates to the contact. `Ok(changed)` counts the changes the contact took; a stale `OldValue` is a save conflict.
fn apply(item: &Item, c: &mut Contact, updates: &[(Update, bool)]) -> R<(usize, bool)> {
    let mut changes = 0;
    let mut names = false;
    for (u, _) in updates {
        let (old, new) = (norm(u.old.as_deref()), norm(u.new.as_deref()));
        let stale = |cur: &str| old != cur && !(old.is_empty() && cur.is_empty());
        match slot(c, &u.name) {
            Slot::Text(s) => {
                if stale(s) {
                    return Err(conflict(item));
                }
                *s = new.trim().to_owned();
                changes += 1;
                names |= matches!(u.name.as_str(), "GivenNames" | "MiddleNames" | "Surnames" | "CompanyNames");
            }
            Slot::Email(k) => {
                if stale(c.emails.get(&k).map_or("", String::as_str)) {
                    return Err(conflict(item));
                }
                if new.is_empty() { c.emails.remove(&k) } else { c.emails.insert(k, new.trim().to_owned()) };
                changes += 1;
            }
            Slot::Phone(k) => {
                if stale(c.phones.get(k).map_or("", String::as_str)) {
                    return Err(conflict(item));
                }
                if new.is_empty() { c.phones.remove(k) } else { c.phones.insert(k.into(), new.trim().to_owned()) };
                changes += 1;
            }
            Slot::Address(k) => {
                let (o, n) = (address_parts(u.old.as_deref())?, address_parts(u.new.as_deref())?);
                if o != address_of(c.addresses.get(k)) && o.iter().any(|p| !p.is_empty()) {
                    return Err(conflict(item));
                }
                let [street, city, state, postal_code, country] = n;
                let a = PostalAddress { street, city, state, postal_code, country };
                if a.is_empty() { c.addresses.remove(k) } else { c.addresses.insert(k.into(), a) };
                changes += 1;
            }
            Slot::Body => {
                c.body = if new.is_empty() { None } else { Some(Body::text(new)) };
                changes += 1;
            }
            Slot::Favorite => {
                let parse = |s: &str| s.trim().eq_ignore_ascii_case("true").then_some(true).or_else(|| s.trim().eq_ignore_ascii_case("false").then_some(false));
                let (Some(_), Some(n)) = (parse(old), parse(new)) else {
                    return Err(fault("FormatException", "String was not recognized as a valid Boolean."));
                };
                if n { c.extra.insert("IsFavorite".into(), Value::Bool(true)) } else { c.extra.remove("IsFavorite") };
                changes += 1;
            }
            Slot::None => {}
        }
    }
    Ok((changes, names))
}

/// `DisplayName`, `FileAs` (`LastCommaFirst`) and the subject of a contact from its name parts.
fn set_names(c: &mut Contact, with_file_as: bool) {
    let join = |p: &[&str]| p.iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
    let full = join(&[&c.prefix, &c.given_name, &c.middle_name, &c.surname, &c.suffix]);
    // Without name parts the display name that was given stays.
    if !full.is_empty() {
        c.display_name = full;
    }
    if with_file_as {
        c.extra.insert("FileAsId".into(), json!("LastCommaFirst"));
        let first = join(&[&c.given_name, &c.middle_name]);
        c.file_as = if c.surname.is_empty() || first.is_empty() { join(&[&c.surname, &first]) } else { format!("{}, {first}", c.surname) };
    }
}

/// `Subject` of a contact: its display name, `" - "` and the company (the lab's `EWS GetItem`).
fn subject_of(c: &Contact) -> String {
    match (c.display_name.is_empty(), c.company_name.is_empty()) {
        (_, true) => c.display_name.clone(),
        (true, false) => c.company_name.clone(),
        (false, false) => format!("{} - {}", c.display_name, c.company_name),
    }
}

// ------------------------------------------------------------------ folders

fn is_contact_class(f: &Folder) -> bool {
    f.folder_class.to_ascii_lowercase().starts_with("ipf.contact")
}

/// The contact folders of the mailbox, `Contacts` first (not those below Deleted Items).
async fn contact_folders(state: &AppState, acct: &Account) -> Vec<Folder> {
    let Ok(all) = state.store.folders(acct.id).await else { return Vec::new() };
    let deleted = all.iter().find(|f| f.role.0 == Some(FolderRole::DeletedItems)).map(|f| f.id);
    let below_deleted = |f: &Folder| {
        let mut p = f.parent_id;
        for _ in 0..64 {
            match p {
                Some(id) if Some(id) == deleted => return true,
                Some(id) => p = all.iter().find(|x| x.id == id).and_then(|x| x.parent_id),
                None => return false,
            }
        }
        true
    };
    let mut out: Vec<Folder> = all.iter().filter(|f| is_contact_class(f) && !below_deleted(f)).cloned().collect();
    out.sort_by_key(|f| (f.role.0 != Some(FolderRole::Contacts), f.id));
    out
}

enum Scope {
    One(Folder),
    All,
}

/// `ParentFolderId` / `TargetFolderId` -> the folders it names: a contact folder, or the search folders over all of them.
async fn scope_of(state: &AppState, acct: &Account, ids: &EwsIds, v: &Value) -> Option<Scope> {
    let v = v.get("BaseFolderId").unwrap_or(v);
    let ty = v.get("__type").and_then(Value::as_str).unwrap_or_default();
    let id = v.get("Id").and_then(Value::as_str)?;
    if ty.starts_with("DistinguishedFolderId") {
        return match id {
            "contacts" => state.store.folder_by_role(acct.id, FolderRole::Contacts).await.ok().map(Scope::One),
            // Lab: My Contacts lists the default Contacts folder only; All Contacts and the relevant-contacts view list every contact folder.
            "mycontacts" => state.store.folder_by_role(acct.id, FolderRole::Contacts).await.ok().map(Scope::One),
            "allcontacts" | "relevantcontacts" => Some(Scope::All),
            _ => None,
        };
    }
    let f = state.store.folder(acct.id, ids.folder_store_id(id)?).await.ok()?;
    match f.special.as_deref() {
        Some("mycontacts") => state.store.folder_by_role(acct.id, FolderRole::Contacts).await.ok().map(Scope::One),
        Some("allcontacts" | "relevantcontacts") => Some(Scope::All),
        Some(_) => None,
        None => is_contact_class(&f).then_some(Scope::One(f)),
    }
}

/// The folder a browse `ParentFolderId` names when it is not a contact folder: `FindPeople.CreateFindPeopleBrowseImplementation`
/// sends every `FolderId` / `DistinguishedFolderId` that is not the directory, a public folder or the From Favorite Senders
/// folder to `BrowsePeopleInMailbox`, which binds that folder and answers its person view (for a mail folder, the
/// conversations of its messages). `None` when the id names no folder of this mailbox.
async fn browse_folder(state: &AppState, acct: &Account, ids: &EwsIds, v: &Value) -> Option<Folder> {
    let v = v.get("BaseFolderId").unwrap_or(v);
    let ty = v.get("__type").and_then(Value::as_str).unwrap_or_default();
    let id = v.get("Id").and_then(Value::as_str)?;
    if ty.starts_with("DistinguishedFolderId") {
        if let Some(role) = FolderRole::parse(id) {
            return state.store.folder_by_role(acct.id, role).await.ok();
        }
        // The people folders every mailbox has (`recipientcache`, ...); FindPeople browses the folder itself.
        let key = ex_store::PEOPLE_DISTINGUISHED.iter().find(|k| k.eq_ignore_ascii_case(id))?;
        return state.store.special_folder(acct.id, key).await.ok();
    }
    state.store.folder(acct.id, ids.folder_store_id(id)?).await.ok()
}

// ------------------------------------------------------------------ the persona data contract

fn time(d: DateTime<Utc>) -> String {
    d.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn attributed(v: Value) -> Value {
    json!([{"Value": v, "Attributions": ["0"]}])
}

fn digits(n: &str) -> String {
    let d: String = n.chars().filter(char::is_ascii_digit).collect();
    if n.trim_start().starts_with('+') { format!("+{d}") } else { d }
}

struct Mailbox<'a> {
    ids: &'a EwsIds,
    my_contacts: Option<Folder>,
    /// The addresses of the directory's mailboxes (lower case): their legacy DN and display name.
    internal: std::collections::HashMap<String, (String, String)>,
}

impl Mailbox<'_> {
    fn folder_id(&self, f: &Folder) -> Value {
        json!({"Id": self.ids.folder(f.id), "ChangeKey": self.ids.folder_change_key(f.modseq)})
    }

    /// One source of a persona: `PersonaSchema.Attributions` (`Attribution`) - the item and its folder, and the client that
    /// attributed it ("Outlook", Exchange's attribution for a store item).
    fn attribution(&self, item: &Item, folder: &Folder, index: usize) -> Value {
        json!({"Id": index.to_string(), "SourceId": {"ChangeKey": self.ids.item_change_key(item.modseq), "Id": self.ids.item_of(item)},
            "DisplayName": "Outlook", "IsWritable": true, "IsQuickContact": false, "IsHidden": false,
            "FolderId": self.folder_id(folder), "FolderName": folder.display_name, "IsGuest": false})
    }

    fn email(&self, item: &Item, name: &str, address: &str, index: &str, score: i64) -> Value {
        // Lab: the address of a mailbox of the organization is an `EX` address (its legacy DN) with the directory's display name.
        let (name, shown, routing) = match self.internal.get(&address.to_lowercase()) {
            Some((dn, dir_name)) => (dir_name.as_str(), dn.as_str(), "EX"),
            None => (name, address, "SMTP"),
        };
        json!({"Name": name, "EmailAddress": shown, "RoutingType": routing, "MailboxType": "Contact",
            "ItemId": {"ChangeKey": self.ids.item_change_key(item.modseq), "Id": self.ids.item_of(item)},
            "EmailAddressIndex": index, "RelevanceScore": score, "OriginalDisplayName": address})
    }

    /// The persona of a private distribution list (`PersonaTypeString` DistributionList).
    fn dl_persona(&self, item: &Item, modified: DateTime<Utc>, folder: &Folder) -> Value {
        let name = item.subject.as_str();
        let email = json!({"Name": name, "RoutingType": "MAPIPDL", "MailboxType": "PrivateDL",
            "ItemId": {"ChangeKey": self.ids.item_change_key(item.modseq), "Id": self.ids.item_of(item)}, "EmailAddressIndex": "None", "RelevanceScore": 0});
        let mut o = Map::new();
        o.insert("PersonaId".into(), json!({"Id": self.ids.persona(&self.ids.person_of_item(item.id))}));
        o.insert("PersonaTypeString".into(), json!("DistributionList"));
        o.insert("CreationTimeString".into(), json!(time(item.received_at)));
        o.insert("LastModifiedTimeString".into(), json!(time(modified)));
        o.insert("DisplayName".into(), json!(name));
        o.insert("DisplayNameFirstLast".into(), json!(name));
        o.insert("DisplayNameLastFirst".into(), json!(name));
        o.insert("FileAs".into(), json!(name));
        o.insert("EmailAddress".into(), email.clone());
        o.insert("EmailAddresses".into(), json!([email]));
        o.insert("RelevanceScore".into(), json!(2147483647));
        // Lab: the full persona of a list carries the same data-contract members as a contact (no `Members`).
        arr_into(&mut o, "DisplayNamesArray", name);
        arr_into(&mut o, "FileAsesArray", name);
        o.insert("FileAsId".into(), json!("None"));
        o.insert("ItemLinkIds".into(), Value::Null);
        o.insert("HasActiveDeals".into(), json!("False"));
        o.insert("IsBusinessContact".into(), json!("False"));
        o.insert("AttributedHasActiveDeals".into(), attributed(json!("False")));
        o.insert("AttributedIsBusinessContact".into(), attributed(json!("False")));
        o.insert("SourceMailboxGuids".into(), Value::Null);
        o.insert("LastContactedDate".into(), json!("0001-01-02T00:00:00Z"));
        mapi_nulls(&mut o);
        o.insert(
            "AttributionsArray".into(),
            json!([{"Id": "0", "SourceId": {"ChangeKey": self.ids.item_change_key(item.modseq), "Id": self.ids.item_of(item)}, "DisplayName": "Outlook", "IsWritable": true,
                "IsQuickContact": false, "IsHidden": false, "FolderId": self.folder_id(folder), "FolderName": folder.display_name, "IsGuest": false}]),
        );
        Value::Object(o)
    }

    /// The first-last and last-first display names of a contact: the first candidate of `ContactDisplayNamePropertyRule` with a
/// non-blank value wins (the name parts built to "First Middle Last" / "Last First Middle", or the stored `DisplayName`; then the
/// company, the e-mail display names and addresses, the IM address, the phones, the nickname). No candidate: both are empty.
    fn display_names(c: &Contact) -> (String, String) {
    let join = |p: &[&str]| p.iter().filter(|s| !s.trim().is_empty()).copied().collect::<Vec<_>>().join(" ");
    if [&c.given_name, &c.middle_name, &c.surname, &c.display_name].iter().any(|s| !s.trim().is_empty()) {
        let (fl, lf) = (join(&[&c.given_name, &c.middle_name, &c.surname]), join(&[&c.surname, &c.given_name, &c.middle_name]));
        let dn = c.display_name.as_str();
        return (if fl.is_empty() { dn.to_owned() } else { fl }, if lf.is_empty() { dn.to_owned() } else { lf });
    }
    let email = |n: u8| c.emails.get(&format!("EmailAddress{n}")).map(String::as_str);
    let phone = |k: &str| c.phones.get(k).map(String::as_str);
    let candidates = [
        Some(c.company_name.as_str()),
        email(1),
        email(2),
        email(3),
        c.im.get("ImAddress1").map(String::as_str),
        phone("MobilePhone"),
        phone("HomePhone"),
        phone("BusinessPhone"),
        phone("OtherTelephone"),
        Some(c.nickname.as_str()),
    ];
    match candidates.into_iter().flatten().find(|v| !v.trim().is_empty()) {
        Some(v) => (v.to_owned(), v.to_owned()),
        None => (String::new(), String::new()),
    }
}

/// The persona of a contact with every member the lab writes (`CreatePersona`, `UpdatePersona`, `GetPersona`); `folders` adds
    /// `FolderIds` (the contact folder and My Contacts).
    fn persona(&self, item: &Item, modified: DateTime<Utc>, c: &Contact, folder: &Folder, folders: bool) -> Value {
        let mut o = Map::new();
        let mut put = |k: &str, v: Value| {
            o.insert(k.to_owned(), v);
        };
        let join = |p: &[&str]| p.iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
        let emails: Vec<(usize, &String)> = (1..=3).filter_map(|n| c.emails.get(&format!("EmailAddress{n}")).filter(|e| !e.is_empty()).map(|e| (n, e))).collect();
        let first_email = emails.first().map_or("", |(_, e)| e.as_str());
        // A contact saved without a DisplayName gets "{Title} {First} {Middle}
        // {Last} {Suffix}" (ClientStrings.ContactFullNameFormat; a delimiter shows only between two non-empty parts).
        let display_name = if c.display_name.is_empty() { join(&[&c.prefix, &c.given_name, &c.middle_name, &c.surname, &c.suffix]) } else { c.display_name.clone() };
        let (first_last, last_first) = Self::display_names(c);
        put("PersonaId", json!({"Id": self.ids.persona(&person_of_props(&item.props, self.ids, item.id))}));
        put("PersonaTypeString", json!("Person"));
        put("CreationTimeString", json!(time(item.received_at)));
        put("LastModifiedTimeString", json!(time(modified)));
        if c.extra.get("IsFavorite") == Some(&Value::Bool(true)) {
            put("IsFavorite", json!(true));
        }
        put("DisplayName", json!(display_name));
        put("DisplayNameFirstLast", json!(first_last));
        put("DisplayNameLastFirst", json!(last_first));
        put("FileAs", json!(c.file_as));
        let file_as_id = if c.extra.get("FileAsId").and_then(Value::as_str) == Some("LastCommaFirst") { "LastCommaFirst" } else { "None" };
        put("FileAsId", json!(file_as_id));
        for (k, v) in [("GivenName", &c.given_name), ("MiddleName", &c.middle_name), ("Surname", &c.surname), ("Nickname", &c.nickname), ("Title", &c.job_title), ("Department", &c.department), ("CompanyName", &c.company_name)] {
            if !v.is_empty() {
                put(k, json!(v));
            }
        }
        let shown = if display_name.is_empty() { first_email } else { &display_name };
        if let Some((_, e)) = emails.first() {
            put("EmailAddress", self.email(item, shown, e, "Email1", 2147483647));
        }
        if !emails.is_empty() {
            put("EmailAddresses", Value::Array(emails.iter().map(|(n, e)| self.email(item, shown, e, &format!("Email{n}"), 2147483647)).collect()));
        }
        if let Some(a) = c.addresses.get("Business").filter(|a| !a.city.is_empty()) {
            put("WorkCity", json!(a.city));
        }
        if let Some(a) = c.addresses.get("Home").filter(|a| !a.city.is_empty()) {
            put("HomeCity", json!(a.city));
        }
        if let Some(im) = c.im.get("ImAddress1").filter(|v| !v.is_empty()) {
            put("ImAddress", json!(im));
        }
        put("RelevanceScore", json!(2147483647));
        if folders {
            let mut f = vec![self.folder_id(folder)];
            f.extend(self.my_contacts.iter().map(|m| self.folder_id(m)));
            put("FolderIds", Value::Array(f));
        }
        put(
            "AttributionsArray",
            json!([{"Id": "0", "SourceId": {"ChangeKey": self.ids.item_change_key(item.modseq), "Id": self.ids.item_of(item)}, "DisplayName": "Outlook", "IsWritable": true,
                "IsQuickContact": false, "IsHidden": false, "FolderId": self.folder_id(folder), "FolderName": folder.display_name, "IsGuest": false}]),
        );
        let mut arr = |k: &str, v: &str| {
            if !v.is_empty() {
                o.insert(k.to_owned(), attributed(json!(v)));
            }
        };
        arr("DisplayNamesArray", &display_name);
        arr("FileAsesArray", &c.file_as);
        o.insert("FileAsIdsArray".into(), attributed(json!(file_as_id)));
        let mut arr = |k: &str, v: &str| {
            if !v.is_empty() {
                o.insert(k.to_owned(), attributed(json!(v)));
            }
        };
        arr("GivenNamesArray", &c.given_name);
        arr("MiddleNamesArray", &c.middle_name);
        arr("SurnamesArray", &c.surname);
        arr("NicknamesArray", &c.nickname);
        for (k, key, ty) in [("BusinessPhoneNumbersArray", "BusinessPhone", "Business"), ("HomePhonesArray", "HomePhone", "Home"), ("MobilePhonesArray", "MobilePhone", "Mobile")] {
            if let Some(n) = c.phones.get(key).filter(|n| !n.is_empty()) {
                o.insert(k.into(), attributed(json!({"Number": n, "Type": ty, "NormalizedNumber": digits(n)})));
            }
        }
        for (n, e) in &emails {
            o.insert(format!("Emails{n}Array"), attributed(self.email(item, e, e, "None", 0)));
        }
        arr_into(&mut o, "BusinessHomePagesArray", &c.web_page);
        arr_into(&mut o, "OfficeLocationsArray", &c.office_location);
        for (k, key) in [("BusinessAddressesArray", "Business"), ("HomeAddressesArray", "Home"), ("OtherAddressesArray", "Other")] {
            if let Some(a) = c.addresses.get(key).filter(|a| !a.is_empty()) {
                o.insert(
                    k.into(),
                    attributed(json!({"Street": nz(&a.street), "City": nz(&a.city), "State": nz(&a.state), "Country": nz(&a.country), "PostalCode": nz(&a.postal_code),
                        "PostOfficeBox": null, "Type": key, "LocationUri": first_email, "LocationSource": "Contact"})),
                );
            }
        }
        arr_into(&mut o, "ImAddressesArray", c.im.get("ImAddress1").map_or("", String::as_str));
        arr_into(&mut o, "TitlesArray", &c.job_title);
        arr_into(&mut o, "DepartmentsArray", &c.department);
        arr_into(&mut o, "CompanyNamesArray", &c.company_name);
        o.insert("ItemLinkIds".into(), Value::Null);
        o.insert("HasActiveDeals".into(), json!("False"));
        o.insert("IsBusinessContact".into(), json!("False"));
        o.insert("AttributedHasActiveDeals".into(), attributed(json!("False")));
        o.insert("AttributedIsBusinessContact".into(), attributed(json!("False")));
        o.insert("SourceMailboxGuids".into(), Value::Null);
        o.insert("LastContactedDate".into(), json!("0001-01-02T00:00:00Z"));
        mapi_nulls(&mut o);
        Value::Object(o)
    }

    /// The persona of the contacts that share one `PersonId`. Exchange's `Person.LoadWithGALAggregation` loads the
    /// `Person` of the id, which the people aggregation (`PeopleAggregationExtension`, `PersonPropertyAggregationContext`)
    /// builds from every contact of that id: a scalar member takes the first contact with a non-empty value, a list member
    /// collects each contact's value with its attribution index (`PersonaSchema.Attributions`).
    fn persona_group(&self, group: &[(Source, DateTime<Utc>)], folders: bool) -> Value {
        if let [(s, modified)] = group {
            return self.persona(&s.item, *modified, &s.contact, &s.folder, folders);
        }
        let mut values = Vec::with_capacity(group.len());
        for (i, (s, modified)) in group.iter().enumerate() {
            let mut v = self.persona(&s.item, *modified, &s.contact, &s.folder, false);
            reattribute(&mut v, i);
            values.push(v);
        }
        let mut out = merge_personas(values);
        if folders {
            let mut ids: Vec<Value> = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for (s, _) in group {
                if seen.insert(s.folder.id) {
                    ids.push(self.folder_id(&s.folder));
                }
            }
            if let Some(mc) = &self.my_contacts
                && seen.insert(mc.id)
            {
                ids.push(self.folder_id(mc));
            }
            if let Some(o) = out.as_object_mut() {
                o.insert("FolderIds".into(), Value::Array(ids));
            }
        }
        out
    }
}

/// Gives every attributed member of one contact's persona the index of that contact in the persona.
fn reattribute(v: &mut Value, index: usize) {
    let Some(o) = v.as_object_mut() else { return };
    let idx = index.to_string();
    for (k, val) in o.iter_mut() {
        if k == "AttributionsArray" {
            if let Some(a) = val.as_array_mut() {
                for e in a {
                    if let Some(eo) = e.as_object_mut() {
                        eo.insert("Id".into(), json!(idx));
                    }
                }
            }
        } else if matches!(k.as_str(), "AttributedHasActiveDeals" | "AttributedIsBusinessContact") {
            if let Some(a) = val.as_array_mut() {
                for e in a {
                    if let Some(eo) = e.as_object_mut() {
                        eo.insert("Attributions".into(), json!([idx]));
                    }
                }
            }
        } else if k.ends_with("Array")
            && let Some(a) = val.as_array_mut()
        {
            for e in a {
                if let Some(eo) = e.as_object_mut()
                    && eo.contains_key("Attributions")
                {
                    eo.insert("Attributions".into(), json!([idx]));
                }
            }
        }
    }
}

fn is_empty_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

fn append_array(out: &mut Map<String, Value>, key: &str, val: Value) {
    if let Some(Value::Array(dst)) = out.get_mut(key) {
        if let Value::Array(src) = val {
            dst.extend(src);
        }
    } else {
        out.insert(key.to_owned(), val);
    }
}

/// `AttributedHasActiveDeals` / `AttributedIsBusinessContact`: one value with the attribution of every contact.
fn merge_attributed(out: &mut Map<String, Value>, key: &str, val: Value) {
    let Some(first) = val.as_array().and_then(|a| a.first()) else { return };
    let value = first.get("Value").cloned().unwrap_or(Value::Null);
    let attributions: Vec<Value> = first.get("Attributions").and_then(Value::as_array).cloned().unwrap_or_default();
    if let Some(Value::Array(a)) = out.get_mut(key) {
        if let Some(Value::Object(o)) = a.first_mut() {
            let cur = o.entry("Attributions").or_insert_with(|| json!([]));
            if let Some(cur) = cur.as_array_mut() {
                cur.extend(attributions);
            }
        }
    } else {
        out.insert(key.to_owned(), json!([{"Value": value, "Attributions": attributions}]));
    }
}

fn merge_personas(values: Vec<Value>) -> Value {
    let mut out = Map::new();
    for v in values {
        let Value::Object(map) = v else { continue };
        for (k, val) in map {
            match k.as_str() {
                // One per persona: the id and type, the creation of the first contact and the latest modification.
                "PersonaId" | "PersonaTypeString" | "CreationTimeString" => {
                    out.entry(k).or_insert(val);
                }
                "LastModifiedTimeString" => {
                    let newer = match (out.get(&k).and_then(Value::as_str), val.as_str()) {
                        (Some(a), Some(b)) => b > a,
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    if newer {
                        out.insert(k, val);
                    }
                }
                "RelevanceScore" => {
                    let bigger = out.get(&k).and_then(Value::as_i64).is_none_or(|a| val.as_i64().is_some_and(|b| b > a));
                    if bigger {
                        out.insert(k, val);
                    }
                }
                "IsFavorite" => {
                    if val == json!(true) {
                        out.insert(k, val);
                    }
                }
                "AttributionsArray" | "EmailAddresses" => append_array(&mut out, &k, val),
                _ if k.ends_with("Array") => append_array(&mut out, &k, val),
                "AttributedHasActiveDeals" | "AttributedIsBusinessContact" => merge_attributed(&mut out, &k, val),
                _ => match out.get(&k) {
                    None => {
                        out.insert(k, val);
                    }
                    Some(cur) if is_empty_value(cur) && !is_empty_value(&val) => {
                        out.insert(k, val);
                    }
                    _ => {}
                },
            }
        }
    }
    Value::Object(out)
}

fn arr_into(o: &mut Map<String, Value>, k: &str, v: &str) {
    if !v.is_empty() {
        o.insert(k.to_owned(), attributed(json!(v)));
    }
}

fn nz(s: &str) -> Value {
    if s.is_empty() { Value::Null } else { json!(s) }
}

fn mapi_nulls(o: &mut Map<String, Value>) {
    for k in ["MapiEntryId", "MapiEmailAddress", "MapiAddressType", "MapiSearchKey", "MapiTransmittableDisplayName"] {
        o.insert(k.into(), Value::Null);
    }
    o.insert("MapiSendRichInfo".into(), json!(false));
}

/// The stored modification time of a contact item (the delivery time when it cannot be read).
async fn modified_of(state: &AppState, acct: &Account, item: &Item) -> DateTime<Utc> {
    state.store.item_times(acct.id, item.id).await.map_or(item.received_at, |t| t.modified)
}

async fn mailbox<'a>(state: &AppState, acct: &Account, ids: &'a EwsIds) -> Mailbox<'a> {
    let mut internal = std::collections::HashMap::new();
    if let Ok(snap) = ex_http::directory(state).snapshot().await {
        for a in snap.accounts() {
            let entry = (ex_core::ids::legacy_dn(&a.address), a.display_name.clone());
            for addr in std::iter::once(&a.address).chain(a.aliases.iter()) {
                internal.insert(addr.to_lowercase(), entry.clone());
            }
        }
    }
    Mailbox { ids, my_contacts: state.store.special_folder(acct.id, "mycontacts").await.ok(), internal }
}

// ------------------------------------------------------------------ item access

/// A contact of a persona: the item, its typed contact and the folder it is in. A persona is every contact that
/// carries the same `PersonId` (`ManualLink.LinkContacts` rewrites the `PersonId` of the contacts it merges).
struct Source {
    item: Item,
    contact: Contact,
    folder: Folder,
    person: [u8; 16],
}

/// The contact items of the given folders, in store-id order (the order Exchange's person query aggregates them in).
async fn contact_sources(state: &AppState, acct: &Account, ids: &EwsIds, folders: &[Folder]) -> Vec<Source> {
    let mut out = Vec::new();
    for f in folders {
        for it in state.store.items(acct.id, f.id).await.unwrap_or_default() {
            if it.item_class != CONTACT_CLASS {
                continue;
            }
            let contact = Contact::from_props(&it.props);
            let person = person_of_props(&it.props, ids, it.id);
            out.push(Source { item: it, contact, folder: f.clone(), person });
        }
    }
    out.sort_by_key(|s| s.item.id);
    out
}

/// The contacts of a persona: every contact item of the mailbox whose `PersonId` is `person`. A contact that was moved
/// to Deleted Items still belongs to its persona (`Person.Load` finds it), and so does one in a people folder that is not
/// a user folder (the Recipient Cache; `AllPersonContactsEnumerator` queries the whole store), so this looks into every
/// folder.
async fn sources_of_person(state: &AppState, acct: &Account, ids: &EwsIds, person: &[u8; 16]) -> Vec<Source> {
    let mut out = Vec::new();
    for f in state.store.folders_all(acct.id).await.unwrap_or_default() {
        for it in state.store.items(acct.id, f.id).await.unwrap_or_default() {
            if it.item_class != CONTACT_CLASS {
                continue;
            }
            let person_of_item = person_of_props(&it.props, ids, it.id);
            if person_of_item == *person {
                let contact = Contact::from_props(&it.props);
                out.push(Source { item: it, contact, folder: f.clone(), person: person_of_item });
            }
        }
    }
    out.sort_by_key(|s| s.item.id);
    out
}

/// The first contact item of a persona (the one Exchange's `Person.Load` updates and deletes).
async fn person_item_id(state: &AppState, acct: &Account, ids: &EwsIds, persona: &str) -> Result<Option<i64>, &'static str> {
    let p = EwsIds::person_of_persona(persona).map_err(|_| "ErrorInvalidIdMalformed")?;
    Ok(sources_of_person(state, acct, ids, &p).await.first().map(|s| s.item.id))
}

/// The contact item a store id names.
async fn contact_item(state: &AppState, acct: &Account, id: i64) -> Option<(Item, Contact, Folder)> {
    let item = state.store.item(acct.id, id).await.ok().filter(|i| i.item_class == CONTACT_CLASS)?;
    let folder = state.store.folder(acct.id, item.folder_id).await.ok()?;
    let c = Contact::from_props(&item.props);
    Some((item, c, folder))
}

/// The item classes the people sync reads (`AllContactsFolderValidation`: `IPM.Contact` and `IPM.DistList`, exactly).
pub(crate) fn is_person_item_class(item_class: &str) -> bool {
    item_class == CONTACT_CLASS || item_class == DIST_LIST_CLASS
}

/// The `PersonId` of a contact or a private distribution list (a list is a persona of its own, named by its item).
pub(crate) fn person_of_item(item: &Item, ids: &EwsIds) -> [u8; 16] {
    if item.item_class == DIST_LIST_CLASS { ids.person_of_item(item.id) } else { person_of_props(&item.props, ids, item.id) }
}

/// The personas `SyncPeople` answers (`peoplesync.rs`): `Person.LoadFromContacts` over the contacts of one person, with
/// `FolderIds` (the sync's `FullPersonaShape`).
pub(crate) struct SyncPersonas<'a> {
    m: Mailbox<'a>,
}

impl<'a> SyncPersonas<'a> {
    pub(crate) async fn new(state: &AppState, acct: &Account, ids: &'a EwsIds) -> SyncPersonas<'a> {
        SyncPersonas { m: mailbox(state, acct, ids).await }
    }

    /// The persona of the contacts of one person (or of one list), each with its folder, in store order.
    pub(crate) async fn persona(&self, state: &AppState, acct: &Account, items: Vec<(Item, Folder)>) -> Option<Value> {
        if let Some((item, folder)) = items.iter().find(|(i, _)| i.item_class == DIST_LIST_CLASS) {
            let modified = modified_of(state, acct, item).await;
            return Some(self.m.dl_persona(item, modified, folder));
        }
        let mut group = Vec::with_capacity(items.len());
        for (item, folder) in items {
            let modified = modified_of(state, acct, &item).await;
            let contact = Contact::from_props(&item.props);
            let person = person_of_props(&item.props, self.m.ids, item.id);
            group.push((Source { item, contact, folder, person }, modified));
        }
        (!group.is_empty()).then(|| self.m.persona_group(&group, true))
    }
}

// ------------------------------------------------------------------ actions

async fn create(state: &AppState, acct: &Account, req: &Value) -> R<Value> {
    let b = wrapped(req, "CreatePersonaRequestWrapper")?;
    let ids = EwsIds::new(acct);
    let updates = updates_of(b.get("PropertyUpdates").unwrap_or(&Value::Null))?;
    let Some(parent) = b.get("ParentFolderId").filter(|p| !p.is_null()) else {
        return Err(fault("FaultException", "[CreatePersonaCommand::CreatePersonaCommand] CreatePersonaRequest.parentFolderId is null.\r\nParameter name: CreatePersonaRequest.parentFolderId"));
    };
    if b.get("PropertyUpdates").is_none_or(Value::is_null) {
        return Err(fault("FaultException", "[UpdateCreatePersonaCommandBase::UpdateCreatePersonaCommandBase] UpdateCreatePersonaRequestBase.PropertyUpdates is null.\r\nParameter name: UpdateCreatePersonaRequestBase.PropertyUpdates"));
    }
    let folder = match scope_of(state, acct, &ids, parent).await {
        Some(Scope::One(f)) => f,
        Some(Scope::All) => state.store.folder_by_role(acct.id, FolderRole::Contacts).await.map_err(|_| fault("ErrorItemNotFoundException", NOT_FOUND))?,
        None => match browse_folder(state, acct, &ids, parent).await.filter(is_contact_class) {
            Some(f) => f,
            None => return Err(Fault { code: "ErrorInvalidIdMalformed", exception: "ErrorInvalidIdMalformedException", message: "Id is malformed.".into(), transient: false }),
        },
    };
    let mut c = Contact::default();
    // A new contact has no item yet; the conflict check compares with empty values.
    let blank = blank_item(acct.id, folder.id);
    let (_, _) = apply(&blank, &mut c, &updates)?;
    set_names(&mut c, true);
    let item = state
        .store
        .create_item(acct.id, folder.id, NewItem { item_class: CONTACT_CLASS.into(), subject: subject_of(&c), props: c.to_props(), flags: Default::default(), keywords: c.categories.clone() })
        .await
        .map_err(|e| fault("ServiceDiagnosticException", e.to_string()))?;
    let m = mailbox(state, acct, &ids).await;
    let modified = modified_of(state, acct, &item).await;
    Ok(m.persona(&item, modified, &c, &folder, true))
}

fn blank_item(account_id: i64, folder_id: i64) -> Item {
    Item {
        id: 0,
        account_id,
        folder_id,
        uid: 0,
        item_class: CONTACT_CLASS.into(),
        subject: String::new(),
        from_addr: String::new(),
        to_addrs: String::new(),
        message_id: None,
        sent_at: None,
        received_at: Utc::now(),
        size: 0,
        flags: Default::default(),
        keywords: Vec::new(),
        blob: None,
        props: json!({}),
        modseq: 0,
        created_modseq: 0,
        conv_id: None,
        conv_index: None,
    }
}

/// `UpdatePersonaCommand.UpdatePersona`.
async fn update_persona(state: &AppState, acct: &Account, ids: &EwsIds, persona_id: Option<&str>, updates: &Value) -> R<Value> {
    let Some(pid) = persona_id.filter(|p| !p.is_empty()) else {
        return Err(fault("FaultException", "[UpdatePersonaCommand::UpdatePersonaCommand] UpdatePersonaRequest.PersonaId is null.\r\nParameter name: UpdatePersonaRequest.PersonaId"));
    };
    if updates.is_null() {
        return Err(fault("FaultException", "[UpdateCreatePersonaCommandBase::UpdateCreatePersonaCommandBase] UpdateCreatePersonaRequestBase.PropertyUpdates is null.\r\nParameter name: UpdateCreatePersonaRequestBase.PropertyUpdates"));
    }
    let upd = updates_of(updates)?;
    let found = match person_item_id(state, acct, ids, pid).await {
        Err(code) => return Err(Fault { code, exception: "ErrorInvalidIdMalformedException", message: "Id is malformed.".into(), transient: false }),
        Ok(None) => None,
        Ok(Some(id)) => contact_item(state, acct, id).await,
    };
    let Some((item, mut c, folder)) = found else {
        return Err(fault("NullReferenceException", "Object reference not set to an instance of an object."));
    };
    if let Some((_, false)) = upd.iter().find(|(_, persona)| !persona) {
        return Err(Fault { code: "ErrorInvalidPropertyRequest", exception: "ErrorInvalidPropertyRequestException", message: "Property is not valid for this object type.".into(), transient: false });
    }
    let (changes, names) = apply(&item, &mut c, &upd)?;
    if changes == 0 {
        return Err(fault("ArgumentOutOfRangeException", "Specified argument was out of the range of valid values.\r\nParameter name: bytes"));
    }
    if names {
        set_names(&mut c, names_changed_file_as(&upd));
    }
    let saved = state.store.update_props(acct.id, item.id, &subject_of(&c), &c.to_props()).await.map_err(|e| fault("ServiceDiagnosticException", e.to_string()))?;
    let m = mailbox(state, acct, ids).await;
    let modified = modified_of(state, acct, &saved).await;
    Ok(m.persona(&saved, modified, &c, &folder, true))
}

fn names_changed_file_as(upd: &[(Update, bool)]) -> bool {
    upd.iter().any(|(u, _)| matches!(u.name.as_str(), "GivenNames" | "MiddleNames" | "Surnames"))
}

async fn update_one(state: &AppState, acct: &Account, req: &Value) -> R<Value> {
    let b = wrapped(req, "UpdatePersonaRequestWrapper")?;
    let ids = EwsIds::new(acct);
    update_persona(state, acct, &ids, b.get("PersonaId").and_then(id_of), b.get("PropertyUpdates").unwrap_or(&Value::Null)).await
}

async fn update_many(state: &AppState, acct: &Account, req: &Value) -> R<Value> {
    let b = wrapped(req, "UpdatePersonasRequestWrapper")?;
    let Some(pids) = b.get("PersonaIds").and_then(Value::as_array) else {
        return Err(fault("ArgumentNullException", "Value cannot be null.\r\nParameter name: PersonaIds"));
    };
    if pids.len() > MAX_PERSONAS {
        return Err(fault("NotSupportedException", format!("Cannot update more than {MAX_PERSONAS} personas at a time")));
    }
    let ids = EwsIds::new(acct);
    let none = Value::Null;
    let mut out = Vec::new();
    for (i, p) in pids.iter().enumerate() {
        let u = b.pointer(&format!("/PropertyUpdatesArray/{i}")).unwrap_or(&none);
        out.push(update_persona(state, acct, &ids, id_of(p), u).await?);
    }
    Ok(Value::Array(out))
}

/// `DeletePersonaCommand.DeletePersona`: the contact goes to Deleted Items (`MoveToDeletedItems`); one that is gone is no error.
async fn delete_persona(state: &AppState, acct: &Account, ids: &EwsIds, pid: Option<&str>) -> R<()> {
    let Some(pid) = pid.filter(|p| !p.is_empty()) else {
        return Err(fault("FaultException", "[DeletePersonaCommand::ctor] personaId is null.\r\nParameter name: personaId"));
    };
    let id = match person_item_id(state, acct, ids, pid).await {
        Err(code) => return Err(Fault { code, exception: "ErrorInvalidIdMalformedException", message: "Id is malformed.".into(), transient: false }),
        Ok(id) => id,
    };
    let found = match id {
        Some(id) => contact_item(state, acct, id).await,
        None => None,
    };
    let Some((item, _, _)) = found else {
        return Ok(());
    };
    let deleted = state.store.folder_by_role(acct.id, FolderRole::DeletedItems).await.map_err(|e| fault("ServiceDiagnosticException", e.to_string()))?;
    if item.folder_id != deleted.id {
        state.store.move_item(acct.id, item.id, deleted.id).await.map_err(|e| fault("ServiceDiagnosticException", e.to_string()))?;
    }
    Ok(())
}

async fn delete_one(state: &AppState, acct: &Account, req: &Value) -> R<Value> {
    let ids = EwsIds::new(acct);
    delete_persona(state, acct, &ids, req.get("personaId").and_then(id_of)).await?;
    Ok(json!({"Header": header(true)}))
}

async fn delete_many(state: &AppState, acct: &Account, req: &Value) -> R<Value> {
    let b = wrapped(req, "DeletePersonasRequestWrapper")?;
    let items = b.get("ItemIds").and_then(Value::as_array).ok_or_else(|| fault("NullReferenceException", "Object reference not set to an instance of an object."))?;
    if items.len() > MAX_PERSONAS {
        return Err(fault("NotSupportedException", format!("Cannot delete more than {MAX_PERSONAS} personas at a time")));
    }
    let ids = EwsIds::new(acct);
    for i in items {
        delete_persona(state, acct, &ids, id_of(i)).await?;
    }
    Ok(json!(true))
}

fn error_body(code: &str, message: &str) -> Value {
    json!({"Header": header(false), "Body": {"MessageText": message, "ResponseCode": code, "ResponseClass": "Error", "Persona": null}})
}

async fn get_persona(state: &AppState, acct: &Account, req: &Value) -> R<Value> {
    let b = body_of(req);
    let ids = EwsIds::new(acct);
    let by_id = b.get("PersonaId").and_then(id_of).filter(|s| !s.is_empty());
    let by_mail = b.pointer("/EmailAddress/EmailAddress").and_then(Value::as_str).filter(|s| !s.is_empty());
    // Lab: a `ParentFolderId` naming the `directory` distinguished folder is refused (IdConverter.ConvertFolderIdToIdAndSession).
    if b.get("ParentFolderId").filter(|p| !p.is_null()).and_then(dir_scope).is_some_and(|d| matches!(d, DirScope::Directory)) {
        return Ok(error_body("ErrorInvalidOperation", "The distinguished folder name is unrecognized."));
    }
    // A directory persona id, or an
    // address of the directory (FindPersonaInADByEmailAddress comes first), is answered with the directory's persona.
    let dir_hit = if let Some(g) = by_id.and_then(ad_guid_of_persona) {
        Some(gal_rows(state).await.into_iter().find(|r| r.guid == g))
    } else if by_id.is_none() && let Some(mail) = by_mail {
        let want = ex_directory::normalize_address(mail).to_lowercase();
        let rows = gal_rows(state).await;
        let hit = rows.into_iter().find(|r| r.entry.address.to_lowercase() == want || r.account.as_ref().is_some_and(|a| a.aliases.iter().any(|x| x.to_lowercase() == want)));
        hit.map(Some)
    } else {
        None
    };
    if let Some(hit) = dir_hit {
        let Some(row) = hit else { return Ok(error_body("ErrorItemNotFound", NOT_FOUND)) };
        let Some(folder) = contact_folders(state, acct).await.into_iter().next() else { return Ok(error_body("ErrorItemNotFound", NOT_FOUND)) };
        let m = mailbox(state, acct, &ids).await;
        return Ok(json!({"Header": header(true), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "Persona": m.ad_persona(&row, &folder)}}));
    }
    let m = mailbox(state, acct, &ids).await;
    let found = if let Some(pid) = by_id {
        let Ok(person) = EwsIds::person_of_persona(pid) else {
            return Ok(error_body("ErrorInvalidIdMalformed", "Id is malformed."));
        };
        let sources = sources_of_person(state, acct, &ids, &person).await;
        if !sources.is_empty() {
            Some(sources)
        } else {
            // A private distribution list is a persona of its own (`PersonaTypeString` DistributionList).
            let list = match ids.item_of_person(&person) {
                Some(id) => state.store.item(acct.id, id).await.ok().filter(|i| i.item_class == DIST_LIST_CLASS),
                None => None,
            };
            if let Some(item) = list
                && let Ok(folder) = state.store.folder(acct.id, item.folder_id).await
            {
                let modified = modified_of(state, acct, &item).await;
                return Ok(json!({"Header": header(true), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "Persona": m.dl_persona(&item, modified, &folder)}}));
            }
            // The PersonId of a conversation (the id a mail-folder browse answers): `Person.LoadWithGALAggregation` reads
            // the items whose MapiConversationId is the id, so a conversation persona is answered too.
            if let Some(p) = conversation_persona(state, acct, &m, &person).await {
                return Ok(json!({"Header": header(true), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "Persona": p}}));
            }
            None
        }
    } else if let Some(mail) = by_mail {
        let sources = contact_sources(state, acct, &ids, &contact_folders(state, acct).await).await;
        let mut person = None;
        for s in sources {
            if s.contact.emails.values().any(|e| e.eq_ignore_ascii_case(mail)) {
                person = Some(s.person);
                break;
            }
        }
        match person {
            Some(person) => Some(sources_of_person(state, acct, &ids, &person).await),
            None => None,
        }
    } else {
        return Ok(error_body("ErrorInvalidOperation", "The request is invalid."));
    };
    let Some(sources) = found else {
        return Ok(error_body("ErrorItemNotFound", NOT_FOUND));
    };
    let mut group = Vec::with_capacity(sources.len());
    for s in sources {
        let modified = modified_of(state, acct, &s.item).await;
        group.push((s, modified));
    }
    Ok(json!({"Header": header(true), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "Persona": m.persona_group(&group, false)}}))
}

/// Saves a contact's JSON properties, keeping the subject a contact gets from its names and company.
async fn save_contact(state: &AppState, acct: &Account, item: &Item, props: &Value) -> R<()> {
    let c = Contact::from_props(props);
    state.store.update_props(acct.id, item.id, &subject_of(&c), props).await.map_err(|e| fault("ServiceDiagnosticException", e.to_string()))?;
    Ok(())
}

/// The `PersonId` of a persona id of a link request.
fn person_of_persona_id(v: &Value) -> R<[u8; 16]> {
    let id = id_of(v).filter(|s| !s.is_empty()).ok_or_else(|| fault("ErrorInvalidIdMalformedException", "Id is malformed."))?;
    EwsIds::person_of_persona(id).map_err(|_| fault("ErrorInvalidIdMalformedException", "Id is malformed."))
}

/// The persona of a `PersonId` as the link and unlink commands answer it (`Persona.LoadFromPersonIdWithGalAggregation`).
async fn persona_value_of(state: &AppState, acct: &Account, ids: &EwsIds, person: &[u8; 16]) -> R<Value> {
    let sources = sources_of_person(state, acct, ids, person).await;
    let mut group = Vec::with_capacity(sources.len());
    for s in sources {
        let modified = modified_of(state, acct, &s.item).await;
        group.push((s, modified));
    }
    let m = mailbox(state, acct, ids).await;
    Ok(m.persona_group(&group, false))
}

/// `ManualLink.Link(session, linkingPersonId, linkToPersonId)`: every contact of the linking persona takes the link-to
/// persona's `PersonId`; both personas' link-reject histories merge (without either `PersonId`), and every contact is
/// marked `Linked` and `UserApprovedLink`.
async fn link_mailbox_personas(state: &AppState, acct: &Account, ids: &EwsIds, linking: &[u8; 16], link_to: &[u8; 16]) -> R<()> {
    if linking == link_to {
        return Ok(());
    }
    let linking_contacts = sources_of_person(state, acct, ids, linking).await;
    if linking_contacts.is_empty() {
        return Err(fault("ObjectNotFoundException", "Item not found."));
    }
    let link_to_contacts = sources_of_person(state, acct, ids, link_to).await;
    if link_to_contacts.is_empty() {
        return Err(fault("ObjectNotFoundException", "Item not found."));
    }
    if linking_contacts.len() + link_to_contacts.len() > MAX_CONTACTS_PER_PERSON {
        return Err(fault("InvalidOperationException", "Can't link the selected contacts as they exceed the allowed number of contacts per persona."));
    }
    // ManualLink.LinkContacts: MergeLinkRejectHistory for both lists, then remove both PersonIds.
    let mut history: std::collections::HashSet<[u8; 16]> = std::collections::HashSet::new();
    for s in linking_contacts.iter().chain(link_to_contacts.iter()) {
        history.extend(reject_history(&s.item.props));
    }
    history.remove(linking);
    history.remove(link_to);
    let mut history: Vec<[u8; 16]> = history.into_iter().collect();
    history.sort();
    for s in linking_contacts.iter().chain(link_to_contacts.iter()) {
        let mut props = s.item.props.clone();
        set_person(&mut props, link_to);
        set_prop_bool(&mut props, LINKED, true);
        set_prop_bool(&mut props, USER_APPROVED_LINK, true);
        set_reject_history(&mut props, &history);
        save_contact(state, acct, &s.item, &props).await?;
    }
    Ok(())
}

/// `ManualLink.Link(session, adSession, linkingPersonId, linkToADObjectId)`: the contacts of the persona are approved
/// user links to the directory entry. exmail keeps no GAL link properties, so only the approval flags are recorded.
async fn link_to_directory(state: &AppState, acct: &Account, ids: &EwsIds, linking: &[u8; 16]) -> R<()> {
    let contacts = sources_of_person(state, acct, ids, linking).await;
    if contacts.is_empty() {
        return Err(fault("ObjectNotFoundException", "Item not found."));
    }
    for s in contacts {
        let mut props = s.item.props.clone();
        set_prop_bool(&mut props, LINKED, true);
        set_prop_bool(&mut props, USER_APPROVED_LINK, true);
        save_contact(state, acct, &s.item, &props).await?;
    }
    Ok(())
}

/// `ManualLink.Unlink(session, personId, contactId)`: the contact leaves the persona with a new `PersonId`; the former
/// persona's `PersonId` goes to its link-reject history, and the contacts it left behind record the new id.
async fn unlink_contact(state: &AppState, acct: &Account, ids: &EwsIds, person: &[u8; 16], item_id: i64) -> R<()> {
    let contacts = sources_of_person(state, acct, ids, person).await;
    if contacts.is_empty() {
        return Err(fault("ObjectNotFoundException", "Item not found."));
    }
    let Some(pos) = contacts.iter().position(|s| s.item.id == item_id) else { return Ok(()) };
    // ManualLink.UnlinkContact: a lone contact (or a lone GAL-linked one) has nothing to split.
    if contacts.len() == 1 {
        return Ok(());
    }
    let new_person = new_person();
    let mut props = contacts[pos].item.props.clone();
    set_prop_bool(&mut props, LINKED, false);
    set_person(&mut props, &new_person);
    set_reject_history(&mut props, &[*person]);
    set_prop_bool(&mut props, USER_APPROVED_LINK, false);
    save_contact(state, acct, &contacts[pos].item, &props).await?;
    // The reject history of those left behind: the new id plus their own histories.
    let mut history: std::collections::HashSet<[u8; 16]> = std::collections::HashSet::new();
    history.insert(new_person);
    for (i, s) in contacts.iter().enumerate() {
        if i != pos {
            history.extend(reject_history(&s.item.props));
        }
    }
    let mut history: Vec<[u8; 16]> = history.into_iter().collect();
    history.sort();
    for (i, s) in contacts.iter().enumerate() {
        if i == pos {
            continue;
        }
        let mut props = s.item.props.clone();
        set_prop_bool(&mut props, USER_APPROVED_LINK, true);
        set_reject_history(&mut props, &history);
        // ManualLink.UnlinkContact: a persona that falls from two contacts to one is no longer a linked contact.
        if contacts.len() == 2 {
            set_prop_bool(&mut props, LINKED, false);
        }
        set_person(&mut props, person);
        save_contact(state, acct, &s.item, &props).await?;
    }
    Ok(())
}

/// `LinkPersonasCommand.InternalExecute` (`Owa2.Server.Core.ServiceCommands.LinkPersonas`).
async fn link_personas(state: &AppState, acct: &Account, req: &Value) -> R<Value> {
    let b = wrapped(req, "LinkPersonasRequestWrapper")?;
    let persona_ids: Vec<&Value> = b.get("PersonaIds").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
    let ad_persona = b.get("AdPersonaToBeLinked").filter(|v| !v.is_null());
    if persona_ids.is_empty() || (persona_ids.len() == 1 && ad_persona.is_none()) {
        return Err(fault("NotSupportedException", "Cannot link less than 2 personas."));
    }
    // Every persona has at least one contact, so more ids than the per-persona maximum can never be linked.
    if persona_ids.len() > MAX_CONTACTS_PER_PERSON {
        return Err(fault("InvalidOperationException", "Can't link the selected contacts as they exceed the allowed number of contacts per persona."));
    }
    // Exchange refuses a directory persona among PersonaIds (ErrorInvalidOperationException).
    for p in &persona_ids {
        let id = id_of(p).filter(|s| !s.is_empty()).ok_or_else(|| fault("ErrorInvalidIdMalformedException", "Id is malformed."))?;
        if ad_guid_of_persona(id).is_some() {
            return Err(Fault {
                code: "ErrorInternalServerError",
                exception: "ErrorInvalidOperationException",
                message: "The requested operation is invalid against Active Directory recipients.".into(),
                transient: false,
            });
        }
    }
    if let Some(ad) = ad_persona {
        let id = id_of(ad).filter(|s| !s.is_empty()).ok_or_else(|| fault("ErrorInvalidIdMalformedException", "Id is malformed."))?;
        if ad_guid_of_persona(id).is_none() {
            return Err(fault("NotSupportedException", "AdPersonaToBeLinked must be an AD object."));
        }
    }
    let ids = EwsIds::new(acct);
    let target = person_of_persona_id(persona_ids[0])?;
    for p in &persona_ids[1..] {
        let linking = person_of_persona_id(p)?;
        link_mailbox_personas(state, acct, &ids, &linking, &target).await?;
    }
    if ad_persona.is_some() {
        link_to_directory(state, acct, &ids, &target).await?;
    }
    persona_value_of(state, acct, &ids, &target).await
}

/// `UnlinkPersonaCommand.InternalExecute` (`Services.Wcf.UnlinkPersona`).
async fn unlink_persona(state: &AppState, acct: &Account, req: &Value) -> R<Value> {
    // `OWAService.UnlinkPersona(ItemId personaId, ItemId contactId)`: the two parameters are the body itself (not a
    // one-parameter request wrapper).
    let b = body_of(req);
    let persona_id = b.get("personaId").and_then(id_of).filter(|s| !s.is_empty());
    let contact = b.get("contactId").filter(|v| !v.is_null());
    let (Some(persona_id), Some(contact)) = (persona_id, contact) else {
        let name = if persona_id.is_none() { "personaId" } else { "contactId" };
        return Err(fault("FaultException", format!("Value cannot be null.\r\nParameter name: {name}")));
    };
    let person = EwsIds::person_of_persona(persona_id).map_err(|_| fault("ErrorInvalidIdMalformedException", "Id is malformed."))?;
    let ids = EwsIds::new(acct);
    let contact_id = id_of(contact).filter(|s| !s.is_empty()).ok_or_else(|| fault("ErrorInvalidIdMalformedException", "Id is malformed."))?;
    // `IdConverter.EwsIdIsActiveDirectoryObject`: a GAL contact is unlinked from the directory (no GAL link is kept).
    if ad_guid_of_persona(contact_id).is_none() {
        // `VersionedIdDeserializer.Deserialize(storeObjectId, contactId.ChangeKey)`: the change key is required.
        if contact.get("ChangeKey").and_then(Value::as_str).is_none_or(str::is_empty) {
            return Err(fault("ArgumentNullException", "Value cannot be null.\r\nParameter name: base64ChangeKey"));
        }
        let item_id = ids.item_store_id(contact_id).ok_or_else(|| fault("ErrorInvalidIdMalformedException", "Id is malformed."))?;
        unlink_contact(state, acct, &ids, &person, item_id).await?;
    }
    persona_value_of(state, acct, &ids, &person).await
}

fn get_suggestions(_req: &Value) -> R<Value> {
    // `GetPersonaSuggestions`: no suggestions without linked or similar personas.
    Ok(json!([]))
}

async fn get_notes(state: &AppState, acct: &Account, action: &str, req: &Value) -> R<Value> {
    let (pid, max) = if action == "GetPersonalNotesForPersona" {
        let b = body_of(req);
        (b.get("PersonaId").and_then(id_of), b.get("MaxBytesToFetch").and_then(Value::as_i64).unwrap_or(0))
    } else if action == "GetNotesForPersona" {
        let r = req.get("getNotesForPersonaRequest").filter(|r| r.is_object()).ok_or_else(|| fault("OwaSerializationException", "Cannot deserialize object of type GetNotesForPersonaRequestWrapper"))?;
        (r.get("PersonaId").and_then(id_of), r.get("MaxBytesToFetch").and_then(Value::as_i64).unwrap_or(0))
    } else {
        (req.get("personaId").and_then(id_of), req.get("maxBytesToFetch").and_then(Value::as_i64).unwrap_or(0))
    };
    let ids = EwsIds::new(acct);
    let found = match pid {
        Some(p) => match person_item_id(state, acct, &ids, p).await {
            Ok(Some(id)) => contact_item(state, acct, id).await,
            _ => None,
        },
        None => None,
    };
    // The persona is answered only when at least one notes body exists.
    let Some(text) = found.and_then(|(_, c, _)| c.body).map(|b| b.text).filter(|t| !t.is_empty()) else {
        return Ok(json!({"PersonaWithNotes": null}));
    };
    let mut o = Map::new();
    o.insert("PersonaId".into(), json!({"Id": pid.unwrap_or_default()}));
    o.insert("PersonaTypeString".into(), Value::Null);
    let cap = usize::try_from(max).unwrap_or(0);
    let mut text = text;
    let truncated = cap > 0 && text.len() > cap;
    if truncated {
        let mut end = cap;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    o.insert("BodiesArray".into(), attributed(json!({"BodyType": "Text", "IsTruncated": truncated, "Value": text})));
    o.insert("RelevanceScore".into(), json!(2147483647));
    for k in ["ItemLinkIds", "IsBusinessContact", "AttributedIsBusinessContact", "SourceMailboxGuids", "LastContactedDate"] {
        o.insert(k.into(), Value::Null);
    }
    mapi_nulls(&mut o);
    Ok(json!({"PersonaWithNotes": o}))
}

// ------------------------------------------------------------------ FindPeople

/// `FindPeopleProperties` / `BrowsePeopleInMailbox` additional properties -> the persona members they add.
fn extra_members(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "Title" | "Titles" => &["Title", "TitlesArray"],
        "OfficeLocations" => &["OfficeLocationsArray"],
        "MobilePhones" => &["MobilePhonesArray"],
        "HomePhones" => &["HomePhonesArray"],
        "BusinessPhoneNumbers" => &["BusinessPhoneNumbersArray"],
        "BusinessAddresses" => &["BusinessAddressesArray"],
        "HomeAddresses" => &["HomeAddressesArray"],
        "OtherAddresses" => &["OtherAddressesArray"],
        "Emails1" => &["Emails1Array"],
        "Emails2" => &["Emails2Array"],
        "Emails3" => &["Emails3Array"],
        "MiddleName" => &["MiddleName", "MiddleNamesArray"],
        "LastModifiedTime" => &["LastModifiedTimeString"],
        "Attributions" => &["AttributionsArray"],
        "RelevanceScore" => &["RelevanceScore"],
        "UnreadCount" => &["UnreadCount"],
        "IsFavorite" => &["IsFavorite"],
        "HomeCity" => &["HomeCity"],
        "DisplayNameFirstLastHeader" => &["DisplayNameFirstLastHeader"],
        "DisplayNameLastFirstHeader" => &["DisplayNameLastFirstHeader"],
        "Alias" | "DisplayNamePrefix" | "Generation" | "ThirdPartyPhotoUrls" | "OtherTelephones" => &[],
        _ => return None,
    })
}

const DEFAULT_MEMBERS: &[&str] = &[
    "PersonaId", "PersonaTypeString", "CreationTimeString", "DisplayName", "DisplayNameFirstLast", "DisplayNameLastFirst", "FileAs", "GivenName", "Surname", "CompanyName", "EmailAddress", "EmailAddresses",
    "WorkCity", "HomeCity", "ImAddress", "RelevanceScore", "UnreadCount",
];

/// Whether every token (folded) starts a word of one of the texts; the e-mail addresses count as words, too.
fn words_match(texts: &[&str], tokens: &[String]) -> bool {
    let mut words: Vec<String> = Vec::new();
    // Lab: the word breaker of the index does not index ideographs (a search for them finds nothing), but it breaks a Latin run
    // from the ideographs next to it ("太郎XPT" is found by "xpt").
    let cjk = |c: char| matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff);
    for t in texts {
        let f = fold(t);
        words.extend(f.split(|c: char| !c.is_alphanumeric() && c != '@' && c != '.' || cjk(c)).filter(|w| !w.is_empty()).map(str::to_owned));
        words.extend(f.split(|c: char| !c.is_alphanumeric() || cjk(c)).filter(|w| !w.is_empty()).map(str::to_owned));
    }
    tokens.iter().all(|t| words.iter().any(|w| w.starts_with(t.as_str())))
}

/// The texts of a contact a people search looks into (`PersonaSchema` text properties: names, company, titles, phones, addresses,
/// e-mail addresses, notes).
fn contact_matches(c: &Contact, tokens: &[String]) -> bool {
    let mut texts: Vec<&str> = vec![&c.display_name, &c.file_as, &c.given_name, &c.middle_name, &c.surname, &c.nickname, &c.company_name, &c.department, &c.job_title, &c.office_location, &c.web_page];
    texts.extend(c.emails.values().map(String::as_str));
    texts.extend(c.phones.values().map(String::as_str));
    texts.extend(c.im.values().map(String::as_str));
    for a in c.addresses.values() {
        texts.extend([a.street.as_str(), a.city.as_str(), a.state.as_str(), a.country.as_str(), a.postal_code.as_str()]);
    }
    if let Some(b) = &c.body {
        texts.push(b.text.get(..b.text.len().min(65536)).unwrap_or_default());
    }
    words_match(&texts, tokens)
}

/// The sort keys of one row: those of the request's `SortOrder`; without one, the stored display name and the first-last name
/// (lab: how a search without a sort lists).
fn row_keys(sorts: &[(String, bool)], p: &Value) -> Vec<String> {
    if sorts.is_empty() {
        return vec![collate(p.get("DisplayName").and_then(Value::as_str).unwrap_or_default()), first_last_key(p)];
    }
    sorts.iter().map(|(f, _)| sort_key(p, f)).collect()
}

/// The value of a restriction operand: a `FieldURI` of the persona, or the constant.
fn restriction_value(p: &Value, op: &Value) -> Option<String> {
    let item = op.get("Item").unwrap_or(op);
    if let Some(uri) = item.get("FieldURI").and_then(Value::as_str) {
        let name = persona_member(uri).ok().flatten()?;
        let name = if name == "PersonaType" { "PersonaTypeString".to_owned() } else { name };
        return match p.get(&name)? {
            Value::Null => None,
            Value::String(s) if s.is_empty() => None,
            Value::String(s) => Some(s.clone()),
            Value::Bool(b) => Some(b.to_string()),
            Value::Number(n) => Some(n.to_string()),
            Value::Array(a) if a.is_empty() => None,
            _ => Some("*".into()),
        };
    }
    item.get("Value").and_then(Value::as_str).map(str::to_owned)
}

/// `FindPeople` `AggregationRestriction`: `IsEqualTo`, `Exists`, `And`, `Or`, `Not` over the members of a persona.
fn restriction_holds(p: &Value, r: &Value, depth: usize) -> bool {
    // `RestrictionType` wraps the filter in its `Item`; the filters themselves (`Exists`, `IsEqualTo`, ...) keep theirs.
    let wrapper = r.get("__type").and_then(Value::as_str).is_none_or(|t| t.starts_with("Restriction"));
    let r = if wrapper { r.get("Item").filter(|i| i.is_object()).unwrap_or(r) } else { r };
    if depth > 8 {
        return true;
    }
    let ty = r.get("__type").and_then(Value::as_str).unwrap_or_default();
    let items = || r.get("Items").and_then(Value::as_array).into_iter().flatten().take(32);
    if ty.starts_with("And") {
        items().all(|i| restriction_holds(p, i, depth + 1))
    } else if ty.starts_with("Or") {
        items().any(|i| restriction_holds(p, i, depth + 1))
    } else if ty.starts_with("Not") {
        !restriction_holds(p, r.get("Item").unwrap_or(&Value::Null), depth + 1)
    } else if ty.starts_with("Exists") {
        restriction_value(p, r).is_some()
    } else if ty.starts_with("IsEqualTo") {
        match (r.get("Item").and_then(|i| restriction_value(p, i)), r.get("FieldURIOrConstant").and_then(|i| restriction_value(p, i))) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b),
            _ => false,
        }
    } else {
        true
    }
}

fn find_error(code: &str, message: &str) -> Value {
    json!({"Header": header(false), "Body": {"MessageText": message, "ResponseCode": code, "ResponseClass": "Error", "ResultSet": null, "FirstLoadedRowIndex": 0, "FirstMatchingRowIndex": 0, "TotalNumberOfPeopleInView": 0, "TotalNumberOfFavoritesInView": 0}})
}

/// The group header of a name in the list view: its first letter in lower case; "*" for names outside the Latin alphabet
/// (lab: `FindPeople` answers "x" for "XPT ..." and "*" for a CJK name), "#" for digits.
fn header_letter(key: &str) -> String {
    match key.chars().next() {
        Some(ch) if ch.is_ascii_digit() => "#".into(),
        Some(ch) if ch.is_alphabetic() && (ch as u32) < 0x250 => ch.to_lowercase().to_string(),
        _ => "*".into(),
    }
}

/// A string as the culture-aware comparison of the lab orders it: lower case, accents dropped (so "Müller" sorts before "Multi").
fn fold(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let l = c.to_lowercase().next().unwrap_or(c);
            let f: &str = match l {
                'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ą' => "a",
                'ç' | 'ć' | 'č' => "c",
                'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' | 'ě' => "e",
                'ì' | 'í' | 'î' | 'ï' | 'ī' => "i",
                'ł' => "l",
                'ñ' | 'ń' | 'ň' => "n",
                'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => "o",
                'ř' => "r",
                'ś' | 'š' => "s",
                'ß' => "ss",
                'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' => "u",
                'ý' | 'ÿ' => "y",
                'ź' | 'ż' | 'ž' => "z",
                _ => return vec![l],
            };
            f.chars().collect()
        })
        .collect()
}

/// The sort key of a name: its primary weights (`fold`), then the accents (secondary weights) as a tie-break.
// The store's own collation (native) is approximated by this.
fn collate(s: &str) -> String {
    format!("{}\u{0}{}", fold(s), s.to_lowercase())
}

fn first_last_key(p: &Value) -> String {
    collate(p["DisplayNameFirstLast"].as_str().unwrap_or_default())
}

/// The sort keys of a persona for the `SortOrder` of a FindPeople request (`FindPeopleImplementation`: the sort is by the persona
/// property named; a tie falls to the next entry).
fn sort_key(p: &Value, field: &str) -> String {
    let get = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or_default();
    if field.contains("DisplayNameLastFirst") {
        collate(get("DisplayNameLastFirst"))
    } else if field.contains("CompanyName") {
        collate(get("CompanyName"))
    } else if field.contains("FileAs") {
        collate(get("FileAs"))
    } else if field.contains("DisplayNameFirstLast") {
        first_last_key(p)
    } else {
        String::new()
    }
}

/// The person view of a folder that holds no contacts (`BrowsePeopleInMailbox` over a mail folder): one `Person` per
/// conversation with a message in the folder. Exchange's store groups the expanded conversation rows by
/// `MapiConversationId` (`ConversationMembersQueryResult.GetItems`, `PersonPropertyAggregationContext`) and aggregates a
/// `Person` over each group, so the row's `PersonId` is the conversation id (`PersonaIdConverter.PersonaIdFromPersonId`)
/// and its `CreationTime` the latest source time. The row has no name or e-mail address (the aggregation reads those from
/// contact columns that messages do not have; the lab's Inbox browse answers 51 such rows for 55 messages from 3 senders).
async fn mail_folder_rows(state: &AppState, acct: &Account, ids: &EwsIds, folder: &Folder, header: bool, query: Option<&[String]>) -> Vec<(i64, [u8; 16], Value)> {
    // (conversation, lowest item id of the folder for the row order, latest delivery time)
    let mut convs: Vec<([u8; 16], i64, DateTime<Utc>)> = Vec::new();
    let mut at: std::collections::HashMap<[u8; 16], usize> = std::collections::HashMap::new();
    let mut add = |conv: [u8; 16], id: i64, received: DateTime<Utc>| match at.get(&conv) {
        Some(&i) => {
            convs[i].1 = convs[i].1.min(id);
            convs[i].2 = convs[i].2.max(received);
        }
        None => {
            at.insert(conv, convs.len());
            convs.push((conv, id, received));
        }
    };
    match state.store.folder_conversation_heads(acct.id, folder.id).await.unwrap_or(None) {
        // A query filters the conversation members before the aggregation (`SearchPeopleInMailboxStrategy`); the
        // person's indexed words are those of its messages.
        Some(_) if query.is_some() => {
            for it in state.store.items(acct.id, folder.id).await.unwrap_or_default() {
                if query.is_some_and(|q| !words_match(&[&it.subject, &it.from_addr, &it.to_addrs], q)) {
                    continue;
                }
                add(ex_store::conversation::id(&it.subject), it.id, it.received_at);
            }
        }
        Some(heads) => heads.into_iter().for_each(|h| add(h.conv, h.id, h.received_at)),
        // Not indexed yet (a row the conversation backfill has not reached): hash the subjects instead.
        None => {
            for it in state.store.items(acct.id, folder.id).await.unwrap_or_default() {
                if query.is_some_and(|q| !words_match(&[&it.subject, &it.from_addr, &it.to_addrs], q)) {
                    continue;
                }
                add(ex_store::conversation::id(&it.subject), it.id, it.received_at);
            }
        }
    }
    let mut out = Vec::with_capacity(convs.len());
    for (conv, first, received) in convs {
        let mut p = Map::new();
        p.insert("PersonaId".into(), json!({"Id": ids.persona(&conv)}));
        p.insert("PersonaTypeString".into(), json!("Person"));
        p.insert("CreationTimeString".into(), json!(time(received)));
        p.insert("RelevanceScore".into(), json!(2147483647));
        if header {
            // No display name to take a letter from: the provider's first header ("#") covers the empty string.
            p.insert("DisplayNameFirstLastHeader".into(), json!("#"));
        }
        out.push((first, conv, Value::Object(p)));
    }
    out
}

/// The sources of one conversation persona: every item of the mailbox in that conversation (the conversation view expands
/// a conversation to its members in all folders), oldest first, and the latest delivery time (`CreationTime`).
async fn conversation_sources(
    state: &AppState,
    acct: &Account,
    m: &Mailbox<'_>,
    folders: &std::collections::HashMap<i64, Folder>,
    conv: &[u8; 16],
) -> (Option<DateTime<Utc>>, Vec<Value>) {
    let mut members = state.store.items_by_conversation(acct.id, conv).await.unwrap_or_default();
    members.sort_by_key(|it| (it.received_at, it.id));
    let mut created: Option<DateTime<Utc>> = None;
    let mut out = Vec::with_capacity(members.len());
    for (i, it) in members.iter().enumerate() {
        created = Some(created.map_or(it.received_at, |c| c.max(it.received_at)));
        if let Some(f) = folders.get(&it.folder_id) {
            out.push(m.attribution(it, f, i));
        }
    }
    (created, out)
}

/// The persona of a conversation PersonId of `GetPersona` (`AllPersonContactsEnumerator` finds the items whose
/// `MapiConversationId` is the PersonId), aggregated like the browse row of `BrowsePeopleInMailbox`: the conversation id
/// as the persona id, no name or address (messages carry none of the contact columns), the members as attributions, the
/// latest delivery time as `CreationTime` and the latest modification as `LastModifiedTime`. `None` when no item of the
/// mailbox is in that conversation.
// AllPersonContactsEnumerator.ByPersonId (InternalSchema.MapiConversationId == personId.GetBytes());
// PersonPropertyAggregationStrategy.{CreationTime,LastModifiedTime,RelevanceScore,PersonType}Property.
async fn conversation_persona(state: &AppState, acct: &Account, m: &Mailbox<'_>, conv: &[u8; 16]) -> Option<Value> {
    let mut members = state.store.items_by_conversation(acct.id, conv).await.ok()?;
    if members.is_empty() {
        return None;
    }
    members.sort_by_key(|it| (it.received_at, it.id));
    let folders: std::collections::HashMap<i64, Folder> = state.store.folders(acct.id).await.ok()?.into_iter().map(|f| (f.id, f)).collect();
    let mut created: Option<DateTime<Utc>> = None;
    let mut modified: Option<DateTime<Utc>> = None;
    let mut attributions = Vec::with_capacity(members.len());
    for (i, it) in members.iter().enumerate() {
        created = Some(created.map_or(it.received_at, |c| c.max(it.received_at)));
        if let Ok(t) = state.store.item_times(acct.id, it.id).await {
            modified = Some(modified.map_or(t.modified, |c| c.max(t.modified)));
        }
        if let Some(f) = folders.get(&it.folder_id) {
            attributions.push(m.attribution(it, f, i));
        }
    }
    let mut p = Map::new();
    p.insert("PersonaId".into(), json!({"Id": m.ids.persona(conv)}));
    p.insert("PersonaTypeString".into(), json!("Person"));
    if let Some(t) = created {
        p.insert("CreationTimeString".into(), json!(time(t)));
    }
    if let Some(t) = modified {
        p.insert("LastModifiedTimeString".into(), json!(time(t)));
    }
    // The relevance score aggregation takes the lowest source score (2147483647 when a message has none).
    p.insert("RelevanceScore".into(), json!(2147483647));
    p.insert("AttributionsArray".into(), Value::Array(attributions));
    Some(Value::Object(p))
}

/// Whether an item class is a contact (`ObjectClass.IsContact`: `IPM.Contact` or a class below it).
fn is_contact_item_class(item_class: &str) -> bool {
    let (b, base) = (item_class.as_bytes(), CONTACT_CLASS.as_bytes());
    b.len() >= base.len() && b[..base.len()].eq_ignore_ascii_case(base) && (b.len() == base.len() || b[base.len()] == b'.')
}

/// `ContactSchema.PersonType` of a stored contact: `Person` (1) is the only type BrowsePeopleInMailFolder keeps; a contact
/// without the property is `Unknown` (0), which it skips.
fn contact_person_type(props: &Value) -> Option<i64> {
    match props.get("PersonType") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) if s == "Person" => Some(1),
        Some(Value::String(s)) if s == "DistributionList" => Some(2),
        _ => None,
    }
}

/// The sender -> unread-count map of a folder: one entry per `SenderSmtpAddress`, its value the number of its unread
/// messages (a MAPI group header's `PidTagContentUnreadCount`). Addresses compare case-insensitively.
fn sender_unread_counts(items: &[Item]) -> std::collections::HashMap<String, i64> {
    let mut out: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    for it in items {
        let addr = it.from_addr.trim();
        if addr.is_empty() {
            continue;
        }
        let unread = out.entry(addr.to_lowercase()).or_insert(0);
        if !it.flags.contains(ex_store::Flags::SEEN) {
            *unread += 1;
        }
    }
    out
}

/// One persona of BrowsePeopleInMailFolder: `FindPeopleImplementation.GetPersona` over a Recipient Cache contact, which
/// sets only the id, the display name, the first e-mail address, the IM address, the unread count, the stored relevance
/// score and the type (no creation time, name parts or addresses).
fn sender_persona(ids: &EwsIds, item: &Item, c: &Contact, unread: i64) -> Value {
    let display = if c.display_name.is_empty() { item.subject.clone() } else { c.display_name.clone() };
    let score = item.props.get("RelevanceScore").and_then(Value::as_i64).unwrap_or(2147483647);
    let mut o = Map::new();
    o.insert("PersonaId".into(), json!({"Id": ids.persona(&person_of_props(&item.props, ids, item.id))}));
    o.insert("PersonaTypeString".into(), json!("Person"));
    o.insert("DisplayName".into(), json!(display));
    if let Some(address) = c.emails.get("EmailAddress1").filter(|e| !e.is_empty()) {
        // The routing type is ContactSchema.Email1AddrType, which the recipient cache stores as SMTP.
        let e = json!({"Name": display, "EmailAddress": address, "RoutingType": "SMTP"});
        o.insert("EmailAddress".into(), e.clone());
        o.insert("EmailAddresses".into(), json!([e]));
    }
    if let Some(im) = c.im.get("ImAddress1").filter(|v| !v.is_empty()) {
        o.insert("ImAddress".into(), json!(im));
    }
    // Persona.UnreadCount is emitted only when it is not zero (DataMember EmitDefaultValue = false).
    if unread > 0 {
        o.insert("UnreadCount".into(), json!(unread));
    }
    o.insert("RelevanceScore".into(), json!(score));
    Value::Object(o)
}

/// The person view of the From Favorite Senders folder (`BrowsePeopleInMailFolder`): one persona per sender of the
/// folder's mail, from the Recipient Cache, not one per conversation. The senders with unread mail come first (their
/// unread count is the persona's `UnreadCount`), then those without, up to `MaxRows` (never more than 20).
// A `ClientInfo.OWA` request whose target folder is
// `DefaultFolderType.FromFavoriteSenders` (63) is served by BrowsePeopleInMailFolder. BrowsePeopleInMailFolder.Validate /
// ExecuteInternal / GetSenderDataFromMailFolder / GetPersonasFromRecipientCache; FindPeopleResult.CreateMailFolderBrowseResult
// (no row counters).
async fn favorite_senders(state: &AppState, acct: &Account, ids: &EwsIds, folder: &Folder, b: &Value, keep: &[&str], with_score: bool) -> R<Value> {
    let view = b.get("IndexedPageItemView").filter(|v| v.is_object());
    let max_rows = view.and_then(|v| v.get("MaxEntriesReturned")).and_then(Value::as_i64);
    if max_rows.is_some_and(|n| n <= 0) {
        return Ok(find_error("ErrorInvalidPagingMaxRows", "MaxEntriesReturned must be greater than zero."));
    }
    if view.and_then(|v| v.get("Offset")).and_then(Value::as_i64).unwrap_or(0) != 0 {
        return Ok(find_error("ErrorInvalidIndexedPagingParameters", "The specified indexed paging values are invalid."));
    }
    // No restriction of either kind, no sort.
    if b.get("AggregationRestriction").is_some_and(|r| !r.is_null()) || b.get("Restriction").is_some_and(|r| !r.is_null()) {
        return Ok(find_error("ErrorInvalidRequest", "The request is invalid."));
    }
    if b.get("SortOrder").is_some_and(|s| !s.is_null()) {
        return Ok(find_error("ErrorSortByPropertyIsNotFoundOrNotSupported", "Property specified for sort by argument does not exist or it is not supported."));
    }
    let requested = max_rows.map_or(20, |n| usize::try_from(n).unwrap_or(0).min(20));
    let mut senders = sender_unread_counts(&state.store.items(acct.id, folder.id).await.unwrap_or_default());
    // The Recipient Cache contacts sorted by ContactSchema.RelevanceScore
    // ascending; the enumerator batches 100 rows but walks the folder to its end.
    let mut contacts: Vec<(i64, Item)> = Vec::new();
    if let Ok(rc) = state.store.special_folder(acct.id, RECIPIENT_CACHE).await {
        for it in state.store.items(acct.id, rc.id).await.unwrap_or_default() {
            if !is_contact_item_class(&it.item_class) {
                continue;
            }
            let score = it.props.get("RelevanceScore").and_then(Value::as_i64).unwrap_or(2147483647);
            contacts.push((score, it));
        }
    }
    contacts.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
    let mut personas: Vec<Value> = Vec::with_capacity(requested);
    let mut zero_unread: Vec<(Item, Contact)> = Vec::new();
    for (_, it) in contacts {
        if personas.len() == requested {
            break;
        }
        if contact_person_type(&it.props) != Some(1) {
            continue;
        }
        let c = Contact::from_props(&it.props);
        let Some(address) = c.emails.get("EmailAddress1").filter(|e| !e.is_empty()) else { continue };
        let key = address.to_lowercase();
        // A sender no message of the folder has (or one already answered) does not belong to a favorite sender.
        let Some(&unread) = senders.get(&key) else { continue };
        if unread > 0 {
            personas.push(sender_persona(ids, &it, &c, unread));
        } else {
            zero_unread.push((it, c));
        }
        senders.remove(&key);
    }
    // The zero-unread senders fill the page after every sender with unread mail.
    for (it, c) in zero_unread {
        if personas.len() >= requested {
            break;
        }
        personas.push(sender_persona(ids, &it, &c, 0));
    }
    let page: Vec<Value> = personas.into_iter().map(|p| find_shape(p, keep, with_score)).collect();
    Ok(json!({"Header": header(true), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "ResultSet": page,
        "FirstLoadedRowIndex": 0, "FirstMatchingRowIndex": 0, "TotalNumberOfPeopleInView": 0, "TotalNumberOfFavoritesInView": 0}}))
}

async fn find_people(state: &AppState, acct: &Account, req: &Value) -> R<Value> {
    let b = body_of(req);
    // Lab: the request needs its `IndexedPageItemView` (the data contract member is required).
    if !b.get("IndexedPageItemView").is_some_and(Value::is_object) {
        return Err(fault("OwaSerializationException", "Cannot deserialize object of type FindPeopleJsonRequest"));
    }
    let ids = EwsIds::new(acct);
    // The response shape: `Default` or `IdOnly` plus the additional properties of the folder-browsing / searching set.
    let shape = b.get("PersonaShape").filter(|s| !s.is_null());
    let base = shape.and_then(|s| s.get("BaseShape")).and_then(Value::as_str).unwrap_or("Default");
    if !matches!(base, "Default" | "IdOnly") {
        return Ok(find_error("ErrorInvalidArgument", "Invalid shape specification."));
    }
    let mut keep: Vec<&str> = if base == "IdOnly" { vec!["PersonaId", "PersonaTypeString", "RelevanceScore"] } else { DEFAULT_MEMBERS.to_vec() };
    for p in shape.and_then(|s| s.get("AdditionalProperties")).and_then(Value::as_array).into_iter().flatten() {
        let uri = p.get("FieldURI").and_then(Value::as_str).unwrap_or_default();
        let name = match persona_member(uri) {
            Ok(Some(n)) => n,
            _ => return Ok(find_error("ErrorInvalidArgument", "Invalid shape specification.")),
        };
        let name = name.strip_prefix("DisplayNameFirstLastHeader").map_or(name.clone(), |_| "DisplayNameFirstLastHeader".into());
        match extra_members(&name) {
            Some(m) => keep.extend_from_slice(m),
            None => return Ok(find_error("ErrorInvalidArgument", "Invalid shape specification.")),
        }
    }
    let query: Option<Vec<String>> = b
        .get("QueryString")
        .and_then(Value::as_str)
        .map(|q| q.split(|c: char| c.is_whitespace() || c == ';' || c == '"').filter(|t| !t.is_empty()).take(16).map(fold).collect::<Vec<_>>())
        .filter(|t| !t.is_empty());
    let parent = b.get("ParentFolderId").filter(|p| !p.is_null());
    // The score of the e-mail addresses is a member of the shape only when the request names `RelevanceScore`.
    let with_score = shape.and_then(|s| s.get("AdditionalProperties")).and_then(Value::as_array).is_some_and(|a| a.iter().any(|p| p.get("FieldURI").and_then(Value::as_str).is_some_and(|u| u.ends_with("RelevanceScore"))));
    // A directory / address list parent is served by SearchPeopleInDirectory (with a query) or
    // BrowsePeopleInDirectory (an address list, without one).
    let dir = parent.and_then(dir_scope);
    if let Some(d) = &dir {
        match (d, &query) {
            // Lab: the `directory` distinguished folder cannot be browsed.
            (DirScope::Directory, None) => return Ok(find_error("ErrorInvalidOperation", "The distinguished folder name is unrecognized.")),
            (DirScope::List(_), None) => {
                if b.get("AggregationRestriction").is_some_and(|r| !r.is_null()) || b.get("Restriction").is_some_and(|r| !r.is_null()) {
                    return Ok(find_error("ErrorInvalidArgument", "The request is invalid."));
                }
                if b.get("SortOrder").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
                    return Ok(find_error("ErrorSortByPropertyIsNotFoundOrNotSupported", "The property is not found or not supported for sorting."));
                }
            }
            _ => {}
        }
    }
    if b.get("AggregationRestriction").filter(|r| r.is_object()).and_then(aggregation_error).is_some() {
        return Ok(find_error("ErrorUnsupportedPathForQuery", "The property can not be used with this type of restriction."));
    }
    // A folder that is no contact folder (a mail folder) is browsed as the person view of its conversations instead.
    let mut mail_folder: Option<Folder> = None;
    let folders = if dir.is_some() { Vec::new() } else { match (parent, &query) {
        (Some(p), _) => match scope_of(state, acct, &ids, p).await {
            Some(Scope::One(f)) => vec![f],
            Some(Scope::All) => contact_folders(state, acct).await,
            None => match browse_folder(state, acct, &ids, p).await {
                Some(f) if is_contact_class(&f) => vec![f],
                // A query goes to SearchPeopleInMailbox instead (the conversation view).
                Some(f) if f.special.as_deref() == Some(FROM_FAVORITE_SENDERS) && query.is_none() => {
                    return favorite_senders(state, acct, &ids, &f, b, &keep, with_score).await;
                }
                // A mail folder: one person per conversation with a message in it.
                Some(f) => {
                    mail_folder = Some(f);
                    Vec::new()
                }
                None => {
                    // Lab: an id that is not a folder id at all is malformed; a folder that does not exist is not found.
                    let v = p.get("BaseFolderId").unwrap_or(p);
                    let id = v.get("Id").and_then(Value::as_str).unwrap_or_default();
                    let distinguished = v.get("__type").and_then(Value::as_str).is_some_and(|t| t.starts_with("DistinguishedFolderId"));
                    if !distinguished && ids.folder_store_id(id).is_none() {
                        return Ok(find_error("ErrorInvalidIdMalformed", "Id is malformed."));
                    }
                    return Ok(find_error("ErrorItemNotFound", NOT_FOUND));
                }
            },
        },
        (None, Some(_)) => contact_folders(state, acct).await,
        (None, None) => return Err(Fault { code: "ErrorInternalServerError", exception: "ErrorInternalServerErrorException", message: "An internal server error occurred. The operation failed.".into(), transient: false }),
    } };
    let m = mailbox(state, acct, &ids).await;
    let sorts: Vec<(String, bool)> = b
        .get("SortOrder")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(4)
        .filter_map(|s| Some((s.pointer("/Path/FieldURI").and_then(Value::as_str)?.to_owned(), s.get("Order").and_then(Value::as_str) == Some("Descending"))))
        .collect();
    let restrictions: Vec<&Value> = ["AggregationRestriction", "Restriction"].iter().filter_map(|k| b.get(*k)).filter(|r| r.is_object()).collect();
    let mut keep_dir = keep.clone();
    keep_dir.push("ADObjectId");
    let mut seen = 0usize;
    let mut rows: Vec<(i64, Vec<String>, Value)> = Vec::new();
    // Contacts are grouped by their PersonId: one persona is every contact that carries it (`ManualLink.LinkContacts`
    // merges two personas by rewriting their PersonId).
    let mut sources: Vec<(Source, DateTime<Utc>)> = Vec::new();
    for f in &folders {
        let times = state.store.folder_item_times(acct.id, f.id).await.unwrap_or_default();
        for it in state.store.items(acct.id, f.id).await.unwrap_or_default() {
            if it.item_class == DIST_LIST_CLASS {
                // A private distribution list is a persona of type DistributionList (PersonaTypeString), named by its subject.
                if query.as_ref().is_some_and(|q| !words_match(&[it.subject.as_str()], q)) {
                    continue;
                }
                let mut p = m.dl_persona(&it, times.get(&it.id).map_or(it.received_at, |t| t.modified), f);
                if keep.contains(&"DisplayNameFirstLastHeader") {
                    p["DisplayNameFirstLastHeader"] = json!(header_letter(&first_last_key(&p)));
                }
                seen += 1;
                if !restrictions.iter().all(|r| restriction_holds(&p, r, 0)) {
                    continue;
                }
                rows.push((it.id, row_keys(&sorts, &p), find_shape(p, &keep, with_score)));
                continue;
            }
            if it.item_class != CONTACT_CLASS {
                continue;
            }
            let contact = Contact::from_props(&it.props);
            let person = person_of_props(&it.props, &ids, it.id);
            let modified = times.get(&it.id).map_or(it.received_at, |t| t.modified);
            sources.push((Source { item: it, contact, folder: f.clone(), person }, modified));
        }
    }
    sources.sort_by_key(|(s, _)| s.item.id);
    let mut order: Vec<[u8; 16]> = Vec::new();
    let mut groups: std::collections::HashMap<[u8; 16], Vec<(Source, DateTime<Utc>)>> = std::collections::HashMap::new();
    for (s, modified) in sources {
        let person = s.person;
        if !groups.contains_key(&person) {
            order.push(person);
        }
        groups.entry(person).or_default().push((s, modified));
    }
    for person in order {
        let Some(group) = groups.remove(&person) else { continue };
        if let Some(q) = &query
            && !group.iter().any(|(s, _)| contact_matches(&s.contact, q))
        {
            continue;
        }
        let mut p = m.persona_group(&group, false);
        if keep.contains(&"DisplayNameFirstLastHeader") {
            p["DisplayNameFirstLastHeader"] = json!(header_letter(&first_last_key(&p)));
        }
        seen += 1;
        if !restrictions.iter().all(|r| restriction_holds(&p, r, 0)) {
            continue;
        }
        rows.push((group[0].0.item.id, row_keys(&sorts, &p), find_shape(p, &keep, with_score)));
    }
    // The person view of a mail folder: one row per conversation with a message in it (`BrowsePeopleInMailbox`).
    let mut conversations: std::collections::HashMap<i64, ([u8; 16], Value)> = std::collections::HashMap::new();
    if let Some(f) = &mail_folder {
        for (id, conv, p) in mail_folder_rows(state, acct, &ids, f, keep.contains(&"DisplayNameFirstLastHeader"), query.as_deref()).await {
            seen += 1;
            if !restrictions.iter().all(|r| restriction_holds(&p, r, 0)) {
                continue;
            }
            conversations.insert(id, (conv, p.clone()));
            rows.push((id, row_keys(&sorts, &p), find_shape(p, &keep, with_score)));
        }
    }
    if let Some(d) = &dir {
        for (id, mut p) in directory_rows(state, acct, &m, d, query.as_deref()).await {
            if keep.contains(&"DisplayNameFirstLastHeader") {
                p["DisplayNameFirstLastHeader"] = json!(header_letter(&first_last_key(&p)));
            }
            seen += 1;
            if !restrictions.iter().all(|r| restriction_holds(&p, r, 0)) {
                continue;
            }
            rows.push((id, row_keys(&sorts, &p), find_shape(p, &keep_dir, with_score)));
        }
    }
    // The order: the sort entries of the request, else the newest first.
    if sorts.is_empty() && query.is_some() {
        // Lab: a search without a sort lists by the stored display name, then the first-last name.
        rows.sort_by(|(ia, ka, _), (ib, kb, _)| ka.cmp(kb).then(ia.cmp(ib)));
    } else if sorts.is_empty() {
        rows.sort_by_key(|(id, _, _)| std::cmp::Reverse(*id));
    } else {
        rows.sort_by(|(ia, ka, _), (ib, kb, _)| {
            for (i, (_, desc)) in sorts.iter().enumerate() {
                let o = ka[i].cmp(&kb[i]);
                if o != std::cmp::Ordering::Equal {
                    return if *desc { o.reverse() } else { o };
                }
            }
            ia.cmp(ib)
        });
    }
    // A search that names no folder is SearchPeopleInMailboxAndDirectory:
    // the people of the mailbox first, then those of the global address list by display name (Merge). Lab: a contact that has the
    // address of a directory entry is listed next to it (only a contact with a GALLinkID is the same person).
    if let (None, Some(q)) = (parent, &query) {
        let mut gal: Vec<(Vec<String>, i64, Value)> = Vec::new();
        for (id, p) in directory_rows(state, acct, &m, &DirScope::Directory, Some(q)).await {
            if !restrictions.iter().all(|r| restriction_holds(&p, r, 0)) {
                continue;
            }
            gal.push((row_keys(&[], &p), id, find_shape(p, &keep_dir, with_score)));
        }
        gal.sort_by(|(ka, ia, _), (kb, ib, _)| ka.cmp(kb).then(ia.cmp(ib)));
        rows.extend(gal.into_iter().map(|(k, id, p)| (id, k, p)));
    }
    let total = rows.len();
    // The paging: `IndexedPageView` from the beginning or the end, or seeking the first row at or after a name.
    let view = b.get("IndexedPageItemView").filter(|v| v.is_object());
    let offset = view.and_then(|v| v.get("Offset")).and_then(Value::as_i64).unwrap_or(0);
    // SearchPeopleInMailbox (pagingSupported false) accepts the beginning only.
    if let Some(n) = view.and_then(|v| v.get("MaxEntriesReturned")).and_then(Value::as_i64)
        && n <= 0
    {
        return Ok(find_error("ErrorInvalidPagingMaxRows", "MaxEntriesReturned must be greater than zero."));
    }
    if query.is_some() && offset != 0 {
        return Ok(find_error("ErrorInvalidArgument", "The specified indexed paging values are invalid."));
    }
    let max = view.and_then(|v| v.get("MaxEntriesReturned")).and_then(Value::as_i64).map_or(if query.is_some() { SEARCH_ROWS_DEFAULT } else { MAX_PAGE }, |n| usize::try_from(n).unwrap_or(0).min(MAX_PAGE));
    let seek = view.and_then(|v| v.pointer("/Condition/Item/FieldURIOrConstant/Item/Value")).and_then(Value::as_str).map(fold);
    // A seek positions at the first row at or after the condition (`at`);
    // FirstMatchingRowIndex = min(at, max(0, rows - 1)); the page starts at max(0, at + offset); an indexed view starts at its offset
    // as given (not clamped to the row count) and FirstMatchingRowIndex stays -1.
    let (start, matching) = match &seek {
        Some(name) => {
            let at = rows.iter().position(|(_, k, _)| k.first().is_none_or(|k| k.as_str() >= name.as_str())).unwrap_or(total) as i64;
            ((at + offset).max(0), at.min((total as i64 - 1).max(0)))
        }
        None if view.and_then(|v| v.get("BasePoint")).and_then(Value::as_str) == Some("End") => ((total as i64 - 1 - offset).clamp(0, total as i64), -1),
        None => (offset.max(0), -1),
    };
    let start = start.min(i64::from(i32::MAX)) as usize;
    let picked: Vec<(i64, Value)> = rows.into_iter().skip(start).take(max).map(|(id, _, p)| (id, p)).collect();
    // A conversation persona gets its sources (`Attributions`, `CreationTime`) from the members of the conversation, which
    // the conversation view expands over every folder of the mailbox. Only the rows of the page are read, and only when
    // the sources are asked for.
    let mut page: Vec<Value> = Vec::with_capacity(picked.len());
    if conversations.is_empty() || !keep.contains(&"AttributionsArray") {
        page.extend(picked.into_iter().map(|(_, p)| p));
    } else {
        let folder_map: std::collections::HashMap<i64, Folder> = state.store.folders(acct.id).await.unwrap_or_default().into_iter().map(|f| (f.id, f)).collect();
        for (id, shaped) in picked {
            let Some((conv, content)) = conversations.get(&id) else {
                page.push(shaped);
                continue;
            };
            let (created, attributions) = conversation_sources(state, acct, &m, &folder_map, conv).await;
            let mut p = content.clone();
            if let Some(t) = created {
                p["CreationTimeString"] = json!(time(t));
            }
            p["AttributionsArray"] = Value::Array(attributions);
            page.push(find_shape(p, &keep, with_score));
        }
    }
    // A query that is an address and found
    // nobody is answered with a one-off person.
    let text = b.get("QueryString").and_then(Value::as_str).unwrap_or_default();
    if page.is_empty() && query.is_some() && b.get("ShouldResolveOneOffEmailAddress").and_then(Value::as_bool) == Some(true) && crate::calgroups::smtp_valid(text) {
        let address = json!({"Name": text, "EmailAddress": text, "RoutingType": "SMTP", "MailboxType": "OneOff"});
        page.push(find_shape(
            json!({"PersonaId": {"Id": ids.persona(&new_person())}, "PersonaTypeString": "Person", "DisplayName": text, "EmailAddress": address, "EmailAddresses": [address],
                "RelevanceScore": i32::MAX}),
            &keep,
            with_score,
        ));
    }
    let (loaded, matching) = if query.is_some() { (0, 0) } else { (start as i64, matching) };
    let total = if query.is_some() { 0 } else { seen };
    Ok(json!({"Header": header(true), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "ResultSet": page, "FirstLoadedRowIndex": loaded,
        "FirstMatchingRowIndex": matching, "TotalNumberOfPeopleInView": total, "TotalNumberOfFavoritesInView": 0}}))
}

/// The members of a `FindPeople` row: those of the shape, the rest of the data contract as `null`.
fn find_shape(full: Value, keep: &[&str], with_score: bool) -> Value {
    let Value::Object(f) = full else { return full };
    let mut o = Map::new();
    for (k, v) in f {
        if keep.contains(&k.as_str()) {
            o.insert(k, v);
        }
    }
    if !with_score {
        for k in ["EmailAddress", "EmailAddresses"] {
            let strip = |e: &mut Value| {
                if let Some(m) = e.as_object_mut() {
                    m.remove("RelevanceScore");
                }
            };
            match o.get_mut(k) {
                Some(Value::Array(a)) => a.iter_mut().for_each(strip),
                Some(e) => strip(e),
                None => {}
            }
        }
    }
    for k in ["ItemLinkIds", "IsBusinessContact", "AttributedIsBusinessContact", "SourceMailboxGuids", "LastContactedDate"] {
        o.insert(k.into(), Value::Null);
    }
    mapi_nulls(&mut o);
    Value::Object(o)
}

// ------------------------------------------------------------------ directory personas (the GAL)

/// The id of the persona of a directory object (`IdStorageType` 5: `00 05 | i16 16 | ObjectGuid.ToByteArray()`).
fn ad_persona_id(g: &uuid::Uuid) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD as B64};
    let mut b = vec![0u8, 5];
    b.extend_from_slice(&16i16.to_le_bytes());
    b.extend_from_slice(&g.to_bytes_le());
    B64.encode(b)
}

/// The object GUID of a directory persona id; `None` for any other id.
fn ad_guid_of_persona(s: &str) -> Option<uuid::Uuid> {
    use base64::{Engine, engine::general_purpose::STANDARD as B64};
    let raw = B64.decode(s.trim()).ok()?;
    if raw.len() != 20 || raw[0] != 0 || raw[1] != 5 || raw[2..4] != 16i16.to_le_bytes() {
        return None;
    }
    Some(uuid::Uuid::from_bytes_le(raw[4..20].try_into().ok()?))
}

/// One entry of the global address list as a persona source: its object GUID (exmail derives it from the address), the entry and the
/// mailbox when it is one.
struct DirRow {
    guid: uuid::Uuid,
    entry: ex_directory::GalEntry,
    account: Option<ex_directory::AccountInfo>,
}

async fn gal_rows(state: &AppState) -> Vec<DirRow> {
    let Ok(snap) = ex_http::directory(state).snapshot().await else { return Vec::new() };
    snap.gal()
        .into_iter()
        .map(|entry| {
            let account = match snap.resolve(&entry.address) {
                Some(ex_directory::Recipient::Mailbox(a)) => Some(a),
                _ => None,
            };
            DirRow { guid: ex_core::ids::mailbox_guid(&entry.address), entry, account }
        })
        .collect()
}

/// What `ParentFolderId` of a request names in the directory.
enum DirScope {
    /// The `directory` distinguished folder: only a query is served.
    Directory,
    /// An address list; the entries it holds.
    List(&'static str),
}

const ADDRESS_LISTS: [&str; 6] = ["Default Global Address List", "All Rooms", "All Users", "All Distribution Lists", "All Contacts", "Public Folders"];

fn dir_scope(parent: &Value) -> Option<DirScope> {
    let v = parent.get("BaseFolderId").unwrap_or(parent);
    let ty = v.get("__type").and_then(Value::as_str).unwrap_or_default();
    let id = v.get("Id").and_then(Value::as_str)?;
    if ty.starts_with("DistinguishedFolderId") {
        return (id == "directory").then_some(DirScope::Directory);
    }
    if ty.starts_with("AddressListId") {
        return ADDRESS_LISTS.iter().find(|n| crate::actions::address_list_guid(n).eq_ignore_ascii_case(id)).map(|n| DirScope::List(n));
    }
    None
}

impl DirScope {
    fn holds(&self, r: &DirRow) -> bool {
        use ex_directory::GalKind;
        match self {
            DirScope::Directory => true,
            DirScope::List(n) => match (*n, r.entry.kind) {
                ("Default Global Address List", _) => true,
                ("All Rooms", GalKind::Mailbox(k)) => k == ex_store::AccountKind::Room,
                ("All Rooms", GalKind::Group { room_list, .. }) => room_list,
                ("All Users", GalKind::Mailbox(k)) => !matches!(k, ex_store::AccountKind::Room | ex_store::AccountKind::Equipment),
                ("All Distribution Lists", GalKind::Group { room_list, .. }) => !room_list,
                ("All Contacts", GalKind::Contact) | ("Public Folders", GalKind::PublicFolder) => true,
                _ => false,
            },
        }
    }
}

impl Mailbox<'_> {
    /// The persona of a directory entry (`Persona.LoadFromADContact`): an AD persona has the directory object's GUID as `ADObjectId`,
    /// the attribution "GAL", the display name as both display-name orders, and its address as an `SMTP` mailbox of the entry's kind.
    fn ad_persona(&self, r: &DirRow, folder: &Folder) -> Value {
        use ex_directory::GalKind;
        let attr = |k: &str| r.account.as_ref().and_then(|a| a.attr(k)).unwrap_or_default().to_owned();
        let mut c = Contact { display_name: r.entry.display_name.clone(), ..Contact::default() };
        c.given_name = attr(ex_store::attrs::FIRST_NAME);
        c.surname = attr(ex_store::attrs::LAST_NAME);
        c.company_name = attr(ex_store::attrs::COMPANY);
        c.job_title = attr(ex_store::attrs::TITLE);
        c.department = attr(ex_store::attrs::DEPARTMENT);
        c.emails.insert("EmailAddress1".into(), r.entry.address.clone());
        let plain = Mailbox { ids: self.ids, my_contacts: None, internal: Default::default() };
        let mut p = plain.persona(&blank_item(0, folder.id), Utc::now(), &c, folder, false);
        let (mailbox_type, kind) = match r.entry.kind {
            GalKind::Mailbox(_) => ("Mailbox", "Person"),
            GalKind::Group { .. } => ("PublicDL", "DistributionList"),
            GalKind::Contact => ("Contact", "Person"),
            GalKind::PublicFolder => ("PublicFolder", "Person"),
        };
        let id = ad_persona_id(&r.guid);
        let Some(o) = p.as_object_mut() else { return p };
        o.insert("PersonaId".into(), json!({"Id": id}));
        o.insert("PersonaTypeString".into(), json!(kind));
        o.insert("ADObjectId".into(), json!(r.guid.to_string()));
        for k in ["DisplayNameFirstLast", "DisplayNameLastFirst"] {
            o.insert(k.into(), json!(r.entry.display_name));
        }
        o.remove("FileAsIdsArray");
        o.insert(
            "AttributionsArray".into(),
            json!([{"Id": "0", "SourceId": {"Id": id}, "DisplayName": "GAL", "IsWritable": false, "IsQuickContact": false, "IsHidden": false, "FolderId": null, "FolderName": null, "IsGuest": false}]),
        );
        // Lab: the e-mail arrays of an AD persona keep the address as the name and a relevance score of 0.
        fn mailbox(v: &mut Value, name: &str, mailbox_type: &str, in_array: bool) {
            match v {
                Value::Object(m) => {
                    if m.contains_key("RoutingType") && m.contains_key("EmailAddress") {
                        for k in ["ItemId", "EmailAddressIndex", "OriginalDisplayName"] {
                            m.remove(k);
                        }
                        m.insert("MailboxType".into(), json!(mailbox_type));
                        if !in_array {
                            m.insert("Name".into(), json!(name));
                        }
                        if m.contains_key("RelevanceScore") {
                            m.insert("RelevanceScore".into(), json!(if in_array { 0 } else { 2147483645 }));
                        }
                    }
                    for (k, x) in m.iter_mut() {
                        mailbox(x, name, mailbox_type, in_array || (k.starts_with("Emails") && k.ends_with("Array")));
                    }
                }
                Value::Array(a) => a.iter_mut().for_each(|x| mailbox(x, name, mailbox_type, in_array)),
                _ => {}
            }
        }
        mailbox(&mut p, &r.entry.display_name, mailbox_type, false);
        p
    }
}

/// The rows of the directory a `FindPeople` over it answers (before the restriction, sort and paging).
async fn directory_rows(state: &AppState, acct: &Account, m: &Mailbox<'_>, scope: &DirScope, query: Option<&[String]>) -> Vec<(i64, Value)> {
    let Some(folder) = contact_folders(state, acct).await.into_iter().next() else { return Vec::new() };
    gal_rows(state)
        .await
        .into_iter()
        .filter(|r| scope.holds(r) && query.is_none_or(|q| words_match(&[r.entry.display_name.as_str(), r.entry.address.as_str()], q)))
        .enumerate()
        .map(|(i, r)| (i as i64, m.ad_persona(&r, &folder)))
        .collect()
}

/// Every property of the aggregation restriction must belong to
/// `PersonSchema` (or the group schema), else `ErrorUnsupportedPathForQuery`.
fn aggregation_error(r: &Value) -> Option<String> {
    match r {
        Value::Object(m) => {
            if let Some(u) = m.get("FieldURI").and_then(Value::as_str)
                && !matches!(persona_member(u), Ok(Some(_)))
            {
                return Some(u.to_owned());
            }
            m.values().find_map(aggregation_error)
        }
        Value::Array(a) => a.iter().find_map(aggregation_error),
        _ => None,
    }
}


#[cfg(test)]
mod people_tests {
    use super::*;

    #[test]
    fn person_id_is_the_guid_at_offset_six_of_the_conversation_index() {
        let person: [u8; 16] = std::array::from_fn(|i| i as u8 + 1);
        let ci = person_to_conversation_index(&person);
        assert_eq!(ci.len(), 22);
        assert_eq!(ci[0], 1);
        assert_eq!(&ci[1..6], &[0; 5]);
        assert_eq!(person_of_conversation_index(&ci), Some(person));
        assert_eq!(person_of_conversation_index(&ci[..21]), None);
        let props = json!({"ConversationIndex": B64.encode(ci)});
        assert_eq!(stored_person(&props), Some(person));
        assert_eq!(stored_person(&json!({})), None);
    }

    #[test]
    fn linked_and_reject_history_properties_round_trip() {
        let mut props = json!({});
        let a = [1u8; 16];
        let b = [2u8; 16];
        set_prop_bool(&mut props, LINKED, true);
        set_prop_bool(&mut props, USER_APPROVED_LINK, true);
        set_reject_history(&mut props, &[a, b]);
        assert_eq!(props[LINKED], json!(true));
        assert_eq!(props[USER_APPROVED_LINK], json!(true));
        assert_eq!(reject_history(&props), vec![a, b]);
        set_reject_history(&mut props, &[]);
        assert!(props.get(LINK_REJECT_HISTORY).is_none(), "an empty history deletes the property");
    }

    #[test]
    fn fold_orders_like_the_lab() {
        assert!(fold("Müller-Łukasz XPT") < fold("Multi XPT"));
        assert_eq!(header_letter(&fold("XPT")), "x");
        assert_eq!(header_letter("山田"), "*");
        assert_eq!(header_letter("1abc"), "#");
    }

    #[test]
    fn query_words_start_words_of_any_text() {
        let t = |q: &str| q.split_whitespace().map(fold).collect::<Vec<_>>();
        assert!(words_match(&["XPT Mid Multi", "xpt.multi2@example.test"], &t("xpt multi")));
        assert!(words_match(&["Zoë"], &t("zoe")));
        assert!(!words_match(&["XPT Multi"], &t("multi2")));
    }

    #[test]
    fn restrictions_over_a_persona() {
        let p = json!({"PersonaTypeString": "DistributionList", "EmailAddress": null});
        let eq = json!({"Item": {"__type": "IsEqualTo:#Exchange", "Item": {"FieldURI": "PersonaType"}, "FieldURIOrConstant": {"Item": {"Value": "DistributionList"}}}});
        assert!(restriction_holds(&p, &eq, 0));
        let ex = json!({"Item": {"__type": "Exists:#Exchange", "Item": {"FieldURI": "PersonaEmailAddress"}}});
        assert!(!restriction_holds(&p, &ex, 0));
    }

    #[test]
    fn display_names_follow_the_candidate_priority() {
        let mut c = Contact { display_name: "Dr. Jo Q Smith".into(), given_name: "Jo".into(), surname: "Smith".into(), ..Contact::default() };
        assert_eq!(Mailbox::display_names(&c), ("Jo Smith".into(), "Smith Jo".into()));
        c = Contact { display_name: "Only Display".into(), ..Contact::default() };
        assert_eq!(Mailbox::display_names(&c), ("Only Display".into(), "Only Display".into()));
        c = Contact { company_name: "Acme".into(), ..Contact::default() };
        c.emails.insert("EmailAddress1".into(), "a@b.c".into());
        assert_eq!(Mailbox::display_names(&c).0, "Acme");
        c.company_name.clear();
        assert_eq!(Mailbox::display_names(&c).0, "a@b.c");
        c.emails.clear();
        c.nickname = "Nick".into();
        assert_eq!(Mailbox::display_names(&c).1, "Nick");
        assert_eq!(Mailbox::display_names(&Contact::default()), (String::new(), String::new()));
    }

    #[test]
    fn accents_break_ties_after_the_primary_weights() {
        assert!(collate("Muller") < collate("Müller"));
        assert!(collate("Müller") < collate("Multi"));
    }
}

#[cfg(test)]
mod directory_persona_tests {
    use super::*;

    #[test]
    fn directory_persona_id_round_trips_and_is_not_a_contact_id() {
        let g = uuid::Uuid::new_v4();
        let id = ad_persona_id(&g);
        assert_eq!(ad_guid_of_persona(&id), Some(g));
        assert_eq!(ad_guid_of_persona("AAAA"), None);
        assert!(EwsIds::person_of_persona(&id).is_err());
    }

    #[test]
    fn the_word_breaker_splits_latin_from_ideographs_and_does_not_index_ideographs() {
        let tokens = |q: &str| vec![fold(q)];
        assert!(words_match(&["太郎XPT 山田"], &tokens("xpt")));
        assert!(!words_match(&["太郎XPT 山田"], &tokens("山田")));
    }

    #[test]
    fn aggregation_restrictions_accept_persona_members_only() {
        let ok = json!({"Item": {"__type": "IsEqualTo", "Item": {"FieldURI": "PersonaType"}, "FieldURIOrConstant": {"Item": {"Value": "Person"}}}});
        assert!(aggregation_error(&ok).is_none());
        let bad = json!({"Item": {"__type": "Exists", "Item": {"FieldURI": "Subject"}}});
        assert_eq!(aggregation_error(&bad).as_deref(), Some("Subject"));
        // The filters keep their own `Item`: an `Exists` nested in an `Or` is evaluated, not skipped.
        let p = json!({"EmailAddress": {"EmailAddress": "a@b.test"}});
        let r = json!({"__type": "RestrictionType", "Item": {"__type": "Or", "Items": [{"__type": "Exists", "Item": {"FieldURI": "PersonaEmailAddress"}}]}});
        assert!(restriction_holds(&p, &r, 0));
        assert!(!restriction_holds(&json!({}), &r, 0));
    }
}
