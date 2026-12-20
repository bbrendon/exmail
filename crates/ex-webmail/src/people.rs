//! `/me/contacts`, `/me/contactFolders` and `/me/people`: the contacts of the mailbox shaped like Microsoft Graph's
//! `contact` and `contactFolder` resources, and a people search over the contacts, recent recipients and the global address list.
//!
//! Contacts are the typed contacts of `ex-pim` that every protocol shares, with EWS's keys (`EmailAddress1..3`,
//! `BusinessPhone`, `MobilePhone`, `Home` / `Business` / `Other` addresses), and are written like EWS's CreateItem
//! writes them: a missing display name is made of the given, middle and surname (`autofill_contact`), the item's
//! subject is the display name, the categories are also the item's keywords. Every call is scoped by the session's
//! account; a contact is reachable only while it is an `IPM.Contact` item of a contact folder the client lists.

use crate::api::{self, error, method_not_allowed, ok_json, store_error};
use crate::calendar::json_body;
use crate::event::{self, bad};
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use ex_http::AppState;
use ex_pim::{Contact, PostalAddress};
use ex_store::{Account, AccountKind, Flags, Folder, FolderRole, Item, NewItem};
use serde_json::{Map, Value, json};

/// Largest contact body (JSON with the notes).
const MAX_BODY: usize = 256 << 10;
/// Longest notes.
const MAX_NOTES: usize = 128 << 10;
/// `$top` default and ceiling of a contact list, and of a people search.
const DEFAULT_TOP: usize = 100;
const MAX_TOP: usize = 1000;
const PEOPLE_TOP: usize = 10;
const PEOPLE_MAX_TOP: usize = 50;
/// Newest sent messages whose recipients count as recent recipients of the people search.
const RECENT_ITEMS: i64 = 200;
/// Most contacts read from one folder (a list or a search).
const MAX_SCAN: i64 = 20_000;
/// Longest search text.
const MAX_SEARCH: usize = 255;
/// Graph's phone lists and the contact keys they map to.
const BUSINESS_PHONES: [&str; 2] = ["BusinessPhone", "BusinessPhone2"];
const HOME_PHONES: [&str; 2] = ["HomePhone", "HomePhone2"];
const EMAIL_KEYS: [&str; 3] = ["EmailAddress1", "EmailAddress2", "EmailAddress3"];
const IM_KEYS: [&str; 3] = ["ImAddress1", "ImAddress2", "ImAddress3"];
const ADDRESSES: [(&str, &str); 3] = [("homeAddress", "Home"), ("businessAddress", "Business"), ("otherAddress", "Other")];

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

pub fn claims(segs: &[&str]) -> bool {
    matches!(segs.first(), Some(&("contacts" | "contactFolders" | "people")))
}

pub async fn route(state: &AppState, account: &Account, segs: &[&str], method: &Method, query: &str, body: Body) -> Response {
    let get = method == Method::GET || method == Method::HEAD;
    match (segs, method) {
        (["contactFolders"], _) if get => folders(state, account).await,
        (["contactFolders"], _) => method_not_allowed("GET"),
        (["contactFolders", id], _) if get => folder(state, account, id).await,
        (["contactFolders", _], _) => method_not_allowed("GET"),
        (["contacts"], _) if get => list(state, account, None, query).await,
        (["contactFolders", id, "contacts"], _) if get => list(state, account, Some(id), query).await,
        (["contacts"], &Method::POST) => create(state, account, None, body).await,
        (["contactFolders", id, "contacts"], &Method::POST) => create(state, account, Some(id), body).await,
        (["contacts"] | ["contactFolders", _, "contacts"], _) => method_not_allowed("GET, POST"),
        (["contacts", id], _) if get => get_contact(state, account, id).await,
        (["contacts", id], &Method::PATCH) => patch(state, account, id, body).await,
        (["contacts", id], &Method::DELETE) => delete(state, account, id).await,
        (["contacts", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        (["people"], _) if get => people(state, account, query).await,
        (["people"], _) => method_not_allowed("GET"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

pub(crate) fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The specified object was not found in the store.")
}

pub(crate) fn mutation_error(e: ex_store::Error) -> Response {
    match e {
        ex_store::Error::NotFound => not_found(),
        ex_store::Error::QuotaExceeded(_) => error(StatusCode::INSUFFICIENT_STORAGE, "ErrorQuotaExceeded", "The mailbox is over its quota."),
        e => store_error(e),
    }
}

// ---------------------------------------------------------------------------------------------- folders

fn is_contact_folder(f: &Folder) -> bool {
    !f.deleted && !f.hidden && f.special.is_none() && f.folder_class.to_ascii_lowercase().starts_with("ipf.contact")
}

pub(crate) async fn contact_folders(state: &AppState, account: &Account) -> Result<Vec<Folder>, Response> {
    let mut all: Vec<Folder> = state.store.folders(account.id).await.map_err(store_error)?.into_iter().filter(is_contact_folder).collect();
    all.sort_by_key(|f| (f.role.0 != Some(FolderRole::Contacts), f.id));
    Ok(all)
}

pub(crate) async fn find_folder(state: &AppState, account: &Account, id: Option<&str>) -> Result<Folder, Response> {
    let all = contact_folders(state, account).await?;
    let found = match id {
        None | Some("contacts") => all.into_iter().find(|f| f.role.0 == Some(FolderRole::Contacts)),
        Some(id) => id.parse::<i64>().ok().and_then(|n| all.into_iter().find(|f| f.id == n)),
    };
    found.ok_or_else(|| error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The contact folder does not exist."))
}

fn folder_json(f: &Folder, in_deleted: bool) -> Value {
    json!({
        "id": f.id.to_string(),
        "displayName": f.display_name,
        "parentFolderId": f.parent_id.map(|p| p.to_string()),
        "wellKnownName": f.role.0.map(FolderRole::as_str),
        "inDeletedItems": in_deleted,
    })
}

/// Whether `f` lies below Deleted Items (a contact folder another client, e.g. Hiri's "Suggested Contacts", left
/// there): 365 lists those under "Deleted", not under "Your contacts".
fn below_deleted(f: &Folder, all: &[Folder]) -> bool {
    let mut cur = f.parent_id;
    for _ in 0..64 {
        let Some(p) = cur.and_then(|id| all.iter().find(|x| x.id == id)) else { return false };
        if p.role.0 == Some(FolderRole::DeletedItems) {
            return true;
        }
        cur = p.parent_id;
    }
    false
}

async fn folders(state: &AppState, account: &Account) -> Response {
    let all = tri!(contact_folders(state, account).await);
    let every = match state.store.folders(account.id).await {
        Ok(f) => f,
        Err(e) => return store_error(e),
    };
    ok_json(json!({ "value": all.iter().map(|f| folder_json(f, below_deleted(f, &every))).collect::<Vec<_>>() }))
}

async fn folder(state: &AppState, account: &Account, id: &str) -> Response {
    let f = tri!(find_folder(state, account, Some(id)).await);
    let every = match state.store.folders(account.id).await {
        Ok(f) => f,
        Err(e) => return store_error(e),
    };
    ok_json(folder_json(&f, below_deleted(&f, &every)))
}

// ---------------------------------------------------------------------------------------------- contacts

fn is_contact_item(item: &Item) -> bool {
    item.blob.is_none() && !item.flags.contains(Flags::ASSOCIATED) && item.item_class.to_ascii_lowercase().starts_with("ipm.contact")
}

/// The display name EWS gives a contact (`contact_display_name`): DisplayName, FileAs, or "Given Surname".
/// This is also the item's subject.
fn name_of(c: &Contact) -> String {
    for s in [&c.display_name, &c.file_as] {
        if !s.trim().is_empty() {
            return s.trim().to_owned();
        }
    }
    format!("{} {}", c.given_name.trim(), c.surname.trim()).trim().to_owned()
}

/// What the client shows for a contact: the name above, else the company, else the first e-mail address (365's
/// People list names a contact that has only a company or only an address that way; the stored subject is unchanged).
// 365: owamail People contact row (display name, then company, then e-mail address).
pub(crate) fn display_of(c: &Contact) -> String {
    let n = name_of(c);
    if !n.is_empty() {
        return n;
    }
    if !c.company_name.trim().is_empty() {
        return c.company_name.trim().to_owned();
    }
    c.email_addresses().into_iter().find(|e| !e.trim().is_empty()).unwrap_or_default()
}

fn address_json(a: Option<&PostalAddress>) -> Value {
    let a = a.cloned().unwrap_or_default();
    json!({ "street": a.street, "city": a.city, "state": a.state, "postalCode": a.postal_code, "countryOrRegion": a.country })
}

fn contact_json(item: &Item, c: &Contact) -> Value {
    let name = display_of(c);
    let phones = |keys: &[&str]| keys.iter().filter_map(|k| c.phones.get(*k)).filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>();
    let emails: Vec<Value> = EMAIL_KEYS.iter().filter_map(|k| c.emails.get(*k)).filter(|e| !e.is_empty()).map(|e| json!({ "name": name, "address": e })).collect();
    let mut v = json!({
        "id": item.id.to_string(),
        "changeKey": item.modseq.to_string(),
        "parentFolderId": item.folder_id.to_string(),
        "createdDateTime": event::utc_text(item.received_at),
        "displayName": name,
        "fileAs": c.file_as,
        "givenName": c.given_name,
        "middleName": c.middle_name,
        "surname": c.surname,
        "nickName": c.nickname,
        "title": c.prefix,
        "generation": c.suffix,
        "initials": c.initials,
        "companyName": c.company_name,
        "department": c.department,
        "jobTitle": c.job_title,
        "officeLocation": c.office_location,
        "profession": c.profession,
        "manager": c.manager,
        "assistantName": c.assistant_name,
        "spouseName": c.spouse_name,
        "businessHomePage": c.web_page,
        "birthday": c.birthday.map(event::utc_text),
        "emailAddresses": emails,
        "imAddresses": IM_KEYS.iter().filter_map(|k| c.im.get(*k)).filter(|e| !e.is_empty()).cloned().collect::<Vec<_>>(),
        "businessPhones": phones(&BUSINESS_PHONES),
        "homePhones": phones(&HOME_PHONES),
        "mobilePhone": c.phones.get("MobilePhone").filter(|p| !p.is_empty()),
        "personalNotes": c.body.as_ref().map(|b| b.as_plain()).unwrap_or_default(),
        "categories": c.categories,
        "children": c.children,
    });
    for (field, key) in ADDRESSES {
        v[field] = address_json(c.addresses.get(key));
    }
    v
}

fn text_field(o: &Map<String, Value>, k: &str, max: usize) -> Result<Option<String>, Response> {
    match o.get(k) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(String::new())),
        Some(Value::String(s)) if s.chars().count() <= max => Ok(Some(s.trim().to_owned())),
        Some(Value::String(_)) => Err(bad("ErrorPropertyValidationFailure", &format!("{k} is too long."))),
        Some(_) => Err(bad("ErrorPropertyValidationFailure", &format!("{k} must be a string."))),
    }
}

fn string_list(o: &Map<String, Value>, k: &str, max_items: usize) -> Result<Option<Vec<String>>, Response> {
    match o.get(k) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(Vec::new())),
        Some(Value::Array(a)) if a.len() <= max_items => {
            let mut out = Vec::new();
            for x in a {
                let s = x.as_str().filter(|s| s.chars().count() <= event::MAX_TEXT).ok_or_else(|| bad("ErrorPropertyValidationFailure", &format!("{k} must be a list of strings.")))?;
                if !s.trim().is_empty() {
                    out.push(s.trim().to_owned());
                }
            }
            Ok(Some(out))
        }
        Some(_) => Err(bad("ErrorPropertyValidationFailure", &format!("{k} must be a list of at most {max_items}."))),
    }
}

/// Puts `values` in the slots `keys` of `map` (emptied slots are removed).
fn fill(map: &mut std::collections::BTreeMap<String, String>, keys: &[&str], values: &[String]) {
    for (i, k) in keys.iter().enumerate() {
        match values.get(i) {
            Some(v) => {
                map.insert((*k).to_owned(), v.clone());
            }
            None => {
                map.remove(*k);
            }
        }
    }
}

fn parse_birthday(v: &Value) -> Result<Option<DateTime<Utc>>, Response> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => {
            let t = event::parse_instant(s).or_else(|| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok().map(|d| d.and_time(NaiveTime::MIN).and_utc()));
            t.filter(|t| event::sane(*t)).map(Some).ok_or_else(|| bad("ErrorPropertyValidationFailure", "birthday must be a date."))
        }
        _ => Err(bad("ErrorPropertyValidationFailure", "birthday must be a date.")),
    }
}

/// A string field of a contact.
type Slot = fn(&mut Contact) -> &mut String;

/// Applies a Graph contact object to `c`.
fn apply(c: &mut Contact, o: &Map<String, Value>) -> Result<(), Response> {
    let strings: [(&str, Slot); 18] = [
        ("displayName", |c| &mut c.display_name),
        ("fileAs", |c| &mut c.file_as),
        ("givenName", |c| &mut c.given_name),
        ("middleName", |c| &mut c.middle_name),
        ("surname", |c| &mut c.surname),
        ("nickName", |c| &mut c.nickname),
        ("title", |c| &mut c.prefix),
        ("generation", |c| &mut c.suffix),
        ("initials", |c| &mut c.initials),
        ("companyName", |c| &mut c.company_name),
        ("department", |c| &mut c.department),
        ("jobTitle", |c| &mut c.job_title),
        ("officeLocation", |c| &mut c.office_location),
        ("profession", |c| &mut c.profession),
        ("manager", |c| &mut c.manager),
        ("assistantName", |c| &mut c.assistant_name),
        ("spouseName", |c| &mut c.spouse_name),
        ("businessHomePage", |c| &mut c.web_page),
    ];
    for (k, slot) in strings {
        if let Some(v) = text_field(o, k, event::MAX_TEXT)? {
            *slot(c) = v;
        }
    }
    if let Some(e) = o.get("emailAddresses") {
        let list = match e {
            Value::Null => Vec::new(),
            Value::Array(a) if a.len() <= EMAIL_KEYS.len() => {
                let mut v = Vec::new();
                for x in a {
                    let (address, _) = event::parse_email_address(x).ok_or_else(|| bad("ErrorInvalidRecipients", "An e-mail address is not valid."))?;
                    v.push(address);
                }
                v
            }
            _ => return Err(bad("ErrorPropertyValidationFailure", "emailAddresses holds at most 3 addresses.")),
        };
        fill(&mut c.emails, &EMAIL_KEYS, &list);
    }
    if let Some(list) = string_list(o, "businessPhones", BUSINESS_PHONES.len())? {
        fill(&mut c.phones, &BUSINESS_PHONES, &list);
    }
    if let Some(list) = string_list(o, "homePhones", HOME_PHONES.len())? {
        fill(&mut c.phones, &HOME_PHONES, &list);
    }
    if let Some(m) = text_field(o, "mobilePhone", event::MAX_TEXT)? {
        fill(&mut c.phones, &["MobilePhone"], &[m].into_iter().filter(|m| !m.is_empty()).collect::<Vec<_>>());
    }
    if let Some(list) = string_list(o, "imAddresses", IM_KEYS.len())? {
        fill(&mut c.im, &IM_KEYS, &list);
    }
    for (field, key) in ADDRESSES {
        match o.get(field) {
            None => {}
            Some(Value::Null) => {
                c.addresses.remove(key);
            }
            Some(Value::Object(a)) => {
                let mut p = c.addresses.get(key).cloned().unwrap_or_default();
                let slots: [(&str, &mut String); 5] = [("street", &mut p.street), ("city", &mut p.city), ("state", &mut p.state), ("postalCode", &mut p.postal_code), ("countryOrRegion", &mut p.country)];
                for (k, slot) in slots {
                    if let Some(v) = text_field(a, k, event::MAX_TEXT)? {
                        *slot = v;
                    }
                }
                if p.is_empty() {
                    c.addresses.remove(key);
                } else {
                    c.addresses.insert(key.to_owned(), p);
                }
            }
            Some(_) => return Err(bad("ErrorPropertyValidationFailure", &format!("{field} must be a physical address."))),
        }
    }
    if let Some(b) = o.get("birthday") {
        c.birthday = parse_birthday(b)?;
    }
    if let Some(n) = text_field(o, "personalNotes", MAX_NOTES)? {
        c.body = (!n.is_empty()).then(|| ex_pim::Body::text(n));
    }
    if let Some(cats) = string_list(o, "categories", 50)? {
        let mut v: Vec<String> = Vec::new();
        for s in cats {
            if !v.iter().any(|x| x.eq_ignore_ascii_case(&s)) {
                v.push(s);
            }
        }
        c.categories = v;
    }
    if let Some(kids) = string_list(o, "children", 50)? {
        c.children = kids;
    }
    // Exchange (EWS `autofill_contact`): a contact without a display name gets "Given Middle Surname".
    if c.display_name.trim().is_empty() {
        c.display_name = [&c.given_name, &c.middle_name, &c.surname].iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    }
    Ok(())
}

pub(crate) async fn load(state: &AppState, account: &Account, id: &str) -> Result<Item, Response> {
    let n = id.parse::<i64>().ok().filter(|n| *n > 0 && id.len() <= 20).ok_or_else(not_found)?;
    let item = match state.store.item(account.id, n).await {
        Ok(i) => i,
        Err(ex_store::Error::NotFound) => return Err(not_found()),
        Err(e) => return Err(store_error(e)),
    };
    if !is_contact_item(&item) {
        return Err(not_found());
    }
    let folders = contact_folders(state, account).await?;
    if !folders.iter().any(|f| f.id == item.folder_id) {
        return Err(not_found());
    }
    Ok(item)
}

/// `GET /me/contacts` (of a folder): by display name, with `@odata.count`.
async fn list(state: &AppState, account: &Account, folder_id: Option<&str>, query: &str) -> Response {
    let (top, skip) = tri!(api::paging_with(query, DEFAULT_TOP, MAX_TOP));
    // "deleted": the contacts in Deleted Items (365's "Deleted" node), read only.
    let (fid, deleted) = if folder_id == Some("deleted") {
        match state.store.folder_by_role(account.id, FolderRole::DeletedItems).await {
            Ok(f) => (f.id, true),
            Err(ex_store::Error::NotFound) => return ok_json(json!({ "@odata.count": 0, "value": [] })),
            Err(e) => return store_error(e),
        }
    } else {
        (tri!(find_folder(state, account, folder_id).await).id, false)
    };
    let items = match state.store.items_page(account.id, fid, 0, MAX_SCAN).await {
        Ok(i) => i,
        Err(e) => return store_error(e),
    };
    let mut rows: Vec<(String, &Item, Contact)> = items.iter().filter(|i| is_contact_item(i)).map(|i| {
        let c = Contact::from_props(&i.props);
        (display_of(&c).to_lowercase(), i, c)
    }).collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
    let total = rows.len();
    let value: Vec<Value> = rows.iter().skip(skip).take(top).map(|(_, i, c)| contact_json(i, c)).collect();
    let mut body = json!({ "@odata.count": total, "value": value });
    if skip + top < total {
        let path = match folder_id {
            None => "contacts".to_owned(),
            Some(_) if deleted => "contactFolders/deleted/contacts".to_owned(),
            Some(_) => format!("contactFolders/{fid}/contacts"),
        };
        body["@odata.nextLink"] = json!(format!("/mail/api/v1/me/{path}?$top={top}&$skip={}", skip + top));
    }
    ok_json(body)
}

async fn get_contact(state: &AppState, account: &Account, id: &str) -> Response {
    let item = tri!(load(state, account, id).await);
    ok_json(contact_json(&item, &Contact::from_props(&item.props)))
}

/// `POST /me/contacts` (or into a contact folder).
async fn create(state: &AppState, account: &Account, folder_id: Option<&str>, body: Body) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    let f = tri!(find_folder(state, account, folder_id).await);
    let mut c = Contact::default();
    tri!(apply(&mut c, &o));
    if display_of(&c).is_empty() {
        return bad("ErrorPropertyValidationFailure", "A contact needs a name, an e-mail address or a company.");
    }
    let subject = name_of(&c);
    let new = NewItem { item_class: ex_pim::CLASS_CONTACT.to_owned(), subject, props: c.to_props(), flags: Flags(0), keywords: c.categories.clone() };
    match state.store.create_item(account.id, f.id, new).await {
        Ok(item) => {
            let item = state.store.item(account.id, item.id).await.unwrap_or(item);
            let mut r = ok_json(contact_json(&item, &Contact::from_props(&item.props)));
            *r.status_mut() = StatusCode::CREATED;
            r
        }
        Err(e) => mutation_error(e),
    }
}

/// `PATCH /me/contacts/{id}`: the fields given; the others stay (and fields other clients set survive).
async fn patch(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    let item = tri!(load(state, account, id).await);
    let old = Contact::from_props(&item.props);
    let mut c = old.clone();
    tri!(apply(&mut c, &o));
    let mut item = match state.store.update_props(account.id, item.id, &name_of(&c), &c.to_props()).await {
        Ok(i) => i,
        Err(e) => return mutation_error(e),
    };
    if c.categories != old.categories {
        let keywords: Vec<String> = item.keywords.iter().filter(|k| k.starts_with(['$', '\\'])).cloned().chain(c.categories.iter().cloned()).collect();
        item = match state.store.set_flags(account.id, item.id, item.flags, Some(&keywords)).await {
            Ok(i) => i,
            Err(e) => return mutation_error(e),
        };
    }
    ok_json(contact_json(&item, &c))
}

/// `DELETE /me/contacts/{id}`: into Deleted Items (from there for good).
async fn delete(state: &AppState, account: &Account, id: &str) -> Response {
    let item = tri!(load(state, account, id).await);
    match ex_assist::calendar::to_deleted(&state.store, account.id, &item).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => mutation_error(e),
    }
}

// ---------------------------------------------------------------------------------------------- people

fn search_text(query: &str) -> Result<String, Response> {
    let raw = query
        .split('&')
        .filter_map(|p| p.split_once('=').or(Some((p, ""))))
        .find(|(k, _)| matches!(percent_encoding::percent_decode_str(k).decode_utf8_lossy().as_ref(), "$search" | "search"))
        .map(|(_, v)| percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().into_owned())
        .unwrap_or_default();
    let s = raw.trim().trim_matches('"').trim().to_owned();
    if s.chars().count() > MAX_SEARCH {
        return Err(bad("ErrorInvalidParameter", "The search text is too long."));
    }
    Ok(s.to_lowercase())
}

/// `$filter=personType/class eq 'Group'` (Graph's people filter; /mail/'s "Mail sent to public groups" search folder
/// picks only distribution groups): true when the query asks for the groups of the directory alone.
fn groups_only(query: &str) -> bool {
    query
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| matches!(percent_encoding::percent_decode_str(k).decode_utf8_lossy().as_ref(), "$filter" | "filter"))
        .is_some_and(|(_, v)| {
            let f = percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().into_owned();
            f.split_whitespace().collect::<Vec<_>>().join(" ").eq_ignore_ascii_case("personType/class eq 'Group'")
        })
}

fn matches(needle: &str, fields: &[&str]) -> bool {
    needle.split_whitespace().all(|w| fields.iter().any(|f| f.to_lowercase().contains(w)))
}

/// `GET /me/people?$search=..&$top=..&$skip=..`: the contacts of the mailbox, then the people the user recently
/// wrote to (the To column of the newest messages in Sent Items, from the item index alone), then the global address
/// list (what is not hidden from it); each person once by e-mail address. Contacts and directory entries are sorted
/// by display name, recent recipients newest first.
async fn people(state: &AppState, account: &Account, query: &str) -> Response {
    let needle = tri!(search_text(query));
    let (top, skip) = tri!(api::paging_with(query, PEOPLE_TOP, PEOPLE_MAX_TOP));
    let wanted = skip + top;
    let groups = groups_only(query);
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut contacts: Vec<(String, Value)> = Vec::new();
    for f in if groups { Vec::new() } else { tri!(contact_folders(state, account).await) } {
        let items = match state.store.items_page(account.id, f.id, 0, MAX_SCAN).await {
            Ok(i) => i,
            Err(e) => return store_error(e),
        };
        for item in items.iter().filter(|i| is_contact_item(i)) {
            let c = Contact::from_props(&item.props);
            let name = display_of(&c);
            let emails = c.email_addresses();
            let mut fields: Vec<&str> = vec![&name, &c.given_name, &c.surname, &c.company_name];
            fields.extend(emails.iter().map(String::as_str));
            if !matches(&needle, &fields) {
                continue;
            }
            let Some(primary) = emails.first() else { continue };
            if !seen.insert(primary.to_lowercase()) {
                continue;
            }
            contacts.push((
                name.to_lowercase(),
                json!({
                    "id": item.id.to_string(),
                    "displayName": name,
                    "givenName": c.given_name,
                    "surname": c.surname,
                    "companyName": c.company_name,
                    "jobTitle": c.job_title,
                    "scoredEmailAddresses": emails.iter().map(|e| json!({ "address": e, "relevanceScore": 1.0 })).collect::<Vec<_>>(),
                    "personType": { "class": "Person", "subclass": "PersonalContact" },
                }),
            ));
        }
    }
    contacts.sort_by(|a, b| a.0.cmp(&b.0));
    let snap = if contacts.len() < wanted || groups {
        match ex_http::directory(state).snapshot().await {
            Ok(s) => Some(s),
            // Contacts and recent recipients are still an answer.
            Err(e) => {
                tracing::warn!(error = %e, "directory unavailable for the people search");
                None
            }
        }
    } else {
        None
    };
    let gal_entries = snap.as_ref().map(|s| s.gal()).unwrap_or_default();
    let mut recent: Vec<(String, Value)> = Vec::new();
    if contacts.len() < wanted && !groups {
        for addr in tri!(recent_recipients(state, account).await) {
            if contacts.len() + recent.len() >= wanted {
                break;
            }
            let name = gal_entries.iter().find(|g| g.address.eq_ignore_ascii_case(&addr)).map(|g| g.display_name.clone()).unwrap_or_default();
            if !matches(&needle, &[&name, &addr]) || !seen.insert(addr.to_lowercase()) {
                continue;
            }
            recent.push((
                String::new(),
                json!({
                    "id": addr.to_lowercase(),
                    "displayName": if name.is_empty() { addr.clone() } else { name },
                    "scoredEmailAddresses": [{ "address": addr, "relevanceScore": 1.0 }],
                    "personType": { "class": "Person", "subclass": "ImplicitContact" },
                }),
            ));
        }
    }
    let mut gal: Vec<(String, Value)> = Vec::new();
    if contacts.len() + recent.len() < wanted {
        for e in &gal_entries {
            if !matches(&needle, &[&e.display_name, &e.address]) || seen.contains(&e.address.to_lowercase()) {
                continue;
            }
            if groups && !matches!(e.kind, ex_directory::GalKind::Group { .. }) {
                continue;
            }
            seen.insert(e.address.to_lowercase());
            let (class, subclass) = match e.kind {
                ex_directory::GalKind::Mailbox(AccountKind::Room) => ("Other", "Room"),
                ex_directory::GalKind::Mailbox(AccountKind::Equipment) => ("Other", "Equipment"),
                ex_directory::GalKind::Mailbox(_) => ("Person", "OrganizationUser"),
                ex_directory::GalKind::Group { .. } => ("Group", "PublicDistributionList"),
                ex_directory::GalKind::Contact => ("Person", "OrganizationContact"),
                ex_directory::GalKind::PublicFolder => ("Other", "PublicFolder"),
            };
            gal.push((
                e.display_name.to_lowercase(),
                json!({
                    "id": e.address,
                    "displayName": e.display_name,
                    "scoredEmailAddresses": [{ "address": e.address, "relevanceScore": 1.0 }],
                    "personType": { "class": class, "subclass": subclass },
                }),
            ));
        }
        gal.sort_by(|a, b| a.0.cmp(&b.0));
    }
    let value: Vec<Value> = contacts.into_iter().chain(recent).chain(gal).skip(skip).take(top).map(|(_, v)| v).collect();
    ok_json(json!({ "value": value }))
}

/// The addresses the user recently wrote to, newest first, each once: the To column of the newest messages in Sent
/// Items (the item index; no message is read).
async fn recent_recipients(state: &AppState, account: &Account) -> Result<Vec<String>, Response> {
    let sent = match state.store.folder_by_role(account.id, FolderRole::SentItems).await {
        Ok(f) => f.id,
        Err(ex_store::Error::NotFound) => return Ok(Vec::new()),
        Err(e) => return Err(store_error(e)),
    };
    let items = state.store.items_page_by_received(account.id, sent, true, true, 0, RECENT_ITEMS).await.map_err(store_error)?;
    let mut out: Vec<String> = Vec::new();
    for a in items.iter().flat_map(|i| i.to_addrs.split(',')).map(str::trim).filter(|a| !a.is_empty()) {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(a)) {
            out.push(a.to_owned());
        }
    }
    Ok(out)
}
