//! `/me/contactLists`: the private distribution lists ("contact lists" in 365's People) of the contact folders.
//!
//! Graph has no such resource; this one follows the style of `/me/contacts`:
//!
//! ```text
//! GET    /me/contactLists                       -> {"value": [list]}  (list: id, changeKey, parentFolderId, displayName, memberCount)
//! POST   /me/contactLists                       {displayName, members?: [member input]} -> 201 list with members
//! GET    /me/contactLists/{id}                  -> list with "members"
//! PATCH  /me/contactLists/{id}                  {displayName?, members?}  (members replaces all)
//! DELETE /me/contactLists/{id}                  -> 204, into Deleted Items
//! GET    /me/contactLists/{id}/members          -> {"value": [member]}
//! POST   /me/contactLists/{id}/members          member input -> 201 member (added once per address)
//! DELETE /me/contactLists/{id}/members/{memberId} -> 204
//! ```
//!
//! A member input is `{"contactId": "<contact id>"}` (the contact's first e-mail address, or `"emailIndex": 0..2`) or
//! `{"name", "address"}` (a GAL entry or a one-off address). A member is `{id, name, address, kind}` with `kind` one of
//! `contact`, `mailbox` (an address of this organization) or `oneOff`; a contact member also has `contactId`.
//!
//! The lists are `IPM.DistList` items stored exactly as EWS's CreateItem of a `DistributionList` stores them
//! (`ex_ews::distlist`: members in the item's props, which MAPI projects to PidLidDistributionListMembers /
//! OneOffMembers / Checksum), so a list made here opens in Outlook and /owa/ and vice versa.
//! The member count is bounded by `ex_ews::distlist::MAX_MEMBERS` (20 000, the same cap EWS, MAPI and the migration tool use).

use crate::api::{error, method_not_allowed, ok_json, store_error};
use crate::calendar::json_body;
use crate::event::{self, bad};
use crate::people::{contact_folders, display_of, find_folder, load, mutation_error, not_found};
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use ex_ews::distlist::{self, Member};
use ex_http::AppState;
use ex_pim::Contact;
use ex_store::{Account, Flags, Item, NewItem};
use serde_json::{Map, Value, json};

/// Largest request body (a list of up to a few thousand members).
const MAX_BODY: usize = 2 << 20;
/// Most list items read from one folder.
/// Longest description (ours).
const MAX_DESCRIPTION: usize = 4096;
const MAX_SCAN: i64 = 20_000;

pub fn claims(segs: &[&str]) -> bool {
    segs.first() == Some(&"contactLists")
}

pub async fn route(state: &AppState, account: &Account, segs: &[&str], method: &Method, _query: &str, body: Body) -> Response {
    let get = method == Method::GET || method == Method::HEAD;
    match (segs, method) {
        (["contactLists"], _) if get => list(state, account).await,
        (["contactLists"], &Method::POST) => create(state, account, body).await,
        (["contactLists"], _) => method_not_allowed("GET, POST"),
        (["contactLists", id], _) if get => get_list(state, account, id).await,
        (["contactLists", id], &Method::PATCH) => patch(state, account, id, body).await,
        (["contactLists", id], &Method::DELETE) => delete(state, account, id).await,
        (["contactLists", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        (["contactLists", id, "members"], _) if get => members(state, account, id).await,
        (["contactLists", id, "members"], &Method::POST) => add_member(state, account, id, body).await,
        (["contactLists", _, "members"], _) => method_not_allowed("GET, POST"),
        (["contactLists", id, "members", key], &Method::DELETE) => remove_member(state, account, id, key).await,
        (["contactLists", _, "members", _], _) => method_not_allowed("DELETE"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

fn is_list(item: &Item) -> bool {
    item.blob.is_none() && !item.flags.contains(Flags::ASSOCIATED) && item.item_class.to_ascii_lowercase().starts_with("ipm.distlist")
}

/// The URL-safe id of a member (EWS's key, base64 of a hash of the address, without the characters a path dislikes).
fn member_id(m: &Member) -> String {
    m.key().replace('+', "-").replace('/', "_").trim_end_matches('=').to_owned()
}

fn list_name(item: &Item) -> String {
    item.props.get("display_name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&item.subject).to_owned()
}

fn member_json(m: &Member) -> Value {
    let kind = match (m.contact_item.is_some(), m.mailbox_type.as_str()) {
        (true, _) => "contact",
        (_, "Mailbox") => "mailbox",
        _ => "oneOff",
    };
    let mut v = json!({"id": member_id(m), "name": m.name, "address": m.email, "kind": kind});
    if let Some(c) = m.contact_item {
        v["contactId"] = json!(c.to_string());
    }
    v
}

fn list_json(item: &Item, with_members: bool) -> Value {
    let members = distlist::members_of(&item.props);
    let mut v = json!({
        "id": item.id.to_string(),
        "changeKey": item.modseq.to_string(),
        "parentFolderId": item.folder_id.to_string(),
        "displayName": list_name(item),
        "memberCount": members.len(),
        "description": item.props.get("body").and_then(Value::as_str).unwrap_or(""),
    });
    if with_members {
        v["members"] = Value::Array(members.iter().map(member_json).collect());
    }
    v
}

async fn load_list(state: &AppState, account: &Account, id: &str) -> Result<Item, Response> {
    let n = id.parse::<i64>().ok().filter(|n| *n > 0 && id.len() <= 20).ok_or_else(not_found)?;
    let item = match state.store.item(account.id, n).await {
        Ok(i) => i,
        Err(ex_store::Error::NotFound) => return Err(not_found()),
        Err(e) => return Err(store_error(e)),
    };
    if !is_list(&item) || !contact_folders(state, account).await?.iter().any(|f| f.id == item.folder_id) {
        return Err(not_found());
    }
    Ok(item)
}

fn name_of(o: &Map<String, Value>) -> Result<Option<String>, Response> {
    match o.get("displayName") {
        None => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() && s.chars().count() <= event::MAX_TEXT => Ok(Some(s.trim().to_owned())),
        Some(_) => Err(bad("ErrorPropertyValidationFailure", "displayName must be a name of 1 to 255 characters.")),
    }
}

/// One member input (see the module docs).
async fn parse_member(state: &AppState, account: &Account, v: &Value) -> Result<Member, Response> {
    let o = v.as_object().ok_or_else(|| bad("ErrorInvalidMailbox", "A member must be an object."))?;
    if let Some(id) = o.get("contactId").and_then(Value::as_str) {
        let item = load(state, account, id).await?;
        let c = Contact::from_props(&item.props);
        let mails = c.email_addresses();
        let idx = o.get("emailIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
        let email = mails.get(idx).cloned().ok_or_else(|| bad("ErrorInvalidMailbox", "The contact has no such e-mail address."))?;
        return Ok(Member { name: display_of(&c), email, routing_type: "SMTP".into(), mailbox_type: "Contact".into(), contact_item: Some(item.id) });
    }
    let (email, name) = event::parse_email_address(v).ok_or_else(|| bad("ErrorInvalidMailbox", "A member needs a valid e-mail address."))?;
    let internal = email.rsplit_once('@').is_some_and(|(_, d)| state.config.domains.iter().any(|x| x.eq_ignore_ascii_case(d)));
    Ok(Member { name: if name.is_empty() { email.clone() } else { name }, email, routing_type: "SMTP".into(), mailbox_type: if internal { "Mailbox" } else { "OneOff" }.into(), contact_item: None })
}

async fn parse_members(state: &AppState, account: &Account, v: &Value) -> Result<Vec<Member>, Response> {
    let a = v.as_array().ok_or_else(|| bad("ErrorPropertyValidationFailure", "members must be a list."))?;
    if a.len() > distlist::MAX_MEMBERS {
        return Err(bad("ErrorPropertyValidationFailure", &format!("A contact list holds at most {} members.", distlist::MAX_MEMBERS)));
    }
    let mut out = Vec::new();
    for x in a {
        distlist::append(&mut out, vec![parse_member(state, account, x).await?]);
    }
    Ok(out)
}

/// `GET /me/contactLists`: every list of the contact folders (not Deleted Items), by name.
async fn list(state: &AppState, account: &Account) -> Response {
    let folders = match contact_folders(state, account).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let mut rows: Vec<(String, Value)> = Vec::new();
    for f in folders {
        let items = match state.store.items_page(account.id, f.id, 0, MAX_SCAN).await {
            Ok(i) => i,
            Err(e) => return store_error(e),
        };
        rows.extend(items.iter().filter(|i| is_list(i)).map(|i| (list_name(i).to_lowercase(), list_json(i, false))));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    ok_json(json!({"@odata.count": rows.len(), "value": rows.into_iter().map(|r| r.1).collect::<Vec<_>>()}))
}

async fn get_list(state: &AppState, account: &Account, id: &str) -> Response {
    match load_list(state, account, id).await {
        Ok(item) => ok_json(list_json(&item, true)),
        Err(r) => r,
    }
}

async fn members(state: &AppState, account: &Account, id: &str) -> Response {
    match load_list(state, account, id).await {
        Ok(item) => ok_json(json!({"value": distlist::members_of(&item.props).iter().map(member_json).collect::<Vec<_>>()})),
        Err(r) => r,
    }
}

/// The list's description (365's "Description" of the new contact list dialog), kept as the stored format's `body`.
fn description_of(o: &Map<String, Value>) -> Result<Option<String>, Response> {
    match o.get("description") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.encode_utf16().count() <= MAX_DESCRIPTION => Ok(Some(s.trim().to_owned())),
        Some(_) => Err(bad("ErrorPropertyValidationFailure", "description must be text of at most 4096 characters.")),
    }
}

/// Sets or clears (empty) the stored description.
fn set_description(props: &mut Value, d: &str) {
    if d.is_empty() {
        if let Some(m) = props.as_object_mut() {
            m.remove("body");
        }
    } else {
        props["body"] = json!(d);
    }
}

/// `POST /me/contactLists`: into Contacts, like EWS's CreateItem of a `DistributionList` (subject = name).
async fn create(state: &AppState, account: &Account, body: Body) -> Response {
    let o = match json_body(body, MAX_BODY).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let name = match name_of(&o) {
        Ok(Some(n)) => n,
        Ok(None) => return bad("ErrorPropertyValidationFailure", "A contact list needs a name."),
        Err(r) => return r,
    };
    let folder = match find_folder(state, account, None).await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let members = match o.get("members") {
        Some(m) => match parse_members(state, account, m).await {
            Ok(m) => m,
            Err(r) => return r,
        },
        None => Vec::new(),
    };
    let mut props = distlist::to_props(None, &name, &members);
    match description_of(&o) {
        Ok(Some(d)) => set_description(&mut props, &d),
        Ok(None) => {}
        Err(r) => return r,
    }
    let new = NewItem { item_class: "IPM.DistList".into(), subject: name.clone(), props, flags: Flags(0), keywords: Vec::new() };
    match state.store.create_item(account.id, folder.id, new).await {
        Ok(item) => {
            let item = state.store.item(account.id, item.id).await.unwrap_or(item);
            let mut r = ok_json(list_json(&item, true));
            *r.status_mut() = StatusCode::CREATED;
            r
        }
        Err(e) => mutation_error(e),
    }
}

/// Writes `name` and `members` back (what the model does not touch stays).
async fn save(state: &AppState, account: &Account, item: &Item, name: &str, members: &[Member], description: Option<&str>) -> Result<Item, Response> {
    let mut props = distlist::to_props(Some(&item.props), name, members);
    if let Some(d) = description {
        set_description(&mut props, d);
    }
    state.store.update_props(account.id, item.id, name, &props).await.map_err(mutation_error)
}

async fn patch(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = match json_body(body, MAX_BODY).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let item = match load_list(state, account, id).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    let name = match name_of(&o) {
        Ok(n) => n.unwrap_or_else(|| list_name(&item)),
        Err(r) => return r,
    };
    let members = match o.get("members") {
        Some(m) => match parse_members(state, account, m).await {
            Ok(m) => m,
            Err(r) => return r,
        },
        None => distlist::members_of(&item.props),
    };
    let description = match description_of(&o) {
        Ok(d) => d,
        Err(r) => return r,
    };
    match save(state, account, &item, &name, &members, description.as_deref()).await {
        Ok(i) => ok_json(list_json(&i, true)),
        Err(r) => r,
    }
}

/// `DELETE`: into Deleted Items (from there for good), as for a contact.
async fn delete(state: &AppState, account: &Account, id: &str) -> Response {
    let item = match load_list(state, account, id).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    match ex_assist::calendar::to_deleted(&state.store, account.id, &item).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => mutation_error(e),
    }
}

async fn add_member(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = match json_body(body, MAX_BODY).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let item = match load_list(state, account, id).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    let m = match parse_member(state, account, &Value::Object(o)).await {
        Ok(m) => m,
        Err(r) => return r,
    };
    let mut members = distlist::members_of(&item.props);
    if members.len() >= distlist::MAX_MEMBERS {
        return bad("ErrorPropertyValidationFailure", &format!("A contact list holds at most {} members.", distlist::MAX_MEMBERS));
    }
    distlist::append(&mut members, vec![m.clone()]);
    if let Err(r) = save(state, account, &item, &list_name(&item), &members, None).await {
        return r;
    }
    let mut r = ok_json(member_json(&m));
    *r.status_mut() = StatusCode::CREATED;
    r
}

async fn remove_member(state: &AppState, account: &Account, id: &str, key: &str) -> Response {
    let item = match load_list(state, account, id).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    let mut members = distlist::members_of(&item.props);
    let before = members.len();
    members.retain(|m| member_id(m) != key);
    if members.len() == before {
        return not_found();
    }
    match save(state, account, &item, &list_name(&item), &members, None).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(r) => r,
    }
}
