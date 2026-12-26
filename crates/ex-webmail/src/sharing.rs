//! Calendar sharing and the calendars of other people, for the calendar's "Share" and "Add calendar".
//!
//! * `/me/calendars/{id}/calendarPermissions` (Graph's `calendarPermission`): the people a calendar folder is shared with,
//!   in OWA's four levels (`CalendarSharingDetailLevel`): `freeBusyRead` (AvailabilityOnly), `limitedRead` (LimitedDetails),
//!   `read` (FullDetails), `write` (Editor). They are entries of the folder's permission table, the same ones
//!   `Add-MailboxFolderPermission` and OWA's `SetCalendarSharingPermissions` write (`ex_owa::calshare_write`).
//!   Only the owner of the mailbox changes them; a non-default calendar allows FullDetails and Editor only
//!   (`CalendarSharingPermissionsUtils.CalculateAllowedDetailLevels`).
//!   Every grant sends the sharing invitation (`IPM.Sharing` with `sharing_metadata.xml`, as OWA's `SendCalendarSharingInvite`).
//! * `/me/sharedCalendars`: the calendars of other people the user keeps in the list (the account setting
//!   `webmail.sharedCalendars`, addresses). With Reviewer rights or more on the owner's default calendar the events come from
//!   `/me/sharedCalendars/{address}/calendarView|events` (the folder rights decide: read, create, edit, delete; private items
//!   masked for a viewer who may not see them); below that, from `getSchedule`, which applies Exchange's free/busy rules.

use crate::api::{error, method_not_allowed, ok_json, store_error};
use crate::calendar::{find_calendar, json_body};
use crate::event::bad;
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_store::{Account, Folder, FolderRole, Trustee, folder_rights as rights};
use serde_json::{Value, json};

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

const MAX_BODY: usize = 4096;
/// Most calendars of other people one list keeps.
const MAX_SHARED: usize = 100;
const SHARED_KEY: &str = "webmail.sharedCalendars";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    FreeBusyRead,
    LimitedRead,
    Read,
    Write,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::FreeBusyRead => "freeBusyRead",
            Role::LimitedRead => "limitedRead",
            Role::Read => "read",
            Role::Write => "write",
        }
    }
    fn parse(s: &str) -> Option<Role> {
        [Role::FreeBusyRead, Role::LimitedRead, Role::Read, Role::Write].into_iter().find(|r| r.name() == s)
    }
    /// The rights `SharingProviderHandlerInternal.InternalPerformInvitation` stores for the level (`ex_owa::calshare_write::rights_for`).
    fn rights(self) -> u32 {
        let vis = rights::VISIBLE;
        match self {
            Role::FreeBusyRead => vis | rights::FREE_BUSY_SIMPLE,
            Role::LimitedRead => vis | rights::FREE_BUSY_SIMPLE | rights::FREE_BUSY_DETAILED,
            Role::Read => rights::ROLE_REVIEWER | vis | rights::FREE_BUSY_SIMPLE | rights::FREE_BUSY_DETAILED,
            Role::Write => rights::ROLE_EDITOR | vis | rights::FREE_BUSY_SIMPLE | rights::FREE_BUSY_DETAILED,
        }
    }
    /// `CalendarSharingPermissionsUtils.GetSharingDetailLevelFromPermissionLevel` for an internal user (`calshare_write::level_of`);
    /// the delegate level is not offered here and reads as the editor.
    fn of(r: u32, is_default: bool) -> Option<Role> {
        if r & rights::EDIT_ANY != 0 {
            return Some(Role::Write);
        }
        if r & rights::READ_ANY != 0 {
            return Some(Role::Read);
        }
        if is_default && r & rights::FREE_BUSY_DETAILED != 0 {
            return Some(Role::LimitedRead);
        }
        if is_default && r & rights::FREE_BUSY_SIMPLE != 0 {
            return Some(Role::FreeBusyRead);
        }
        None
    }
    fn allowed(is_default: bool) -> Vec<&'static str> {
        if is_default { vec!["freeBusyRead", "limitedRead", "read", "write"] } else { vec!["read", "write"] }
    }
}

pub async fn route(state: &AppState, actor: &Account, account: &Account, segs: &[&str], method: &Method, body: Body) -> Response {
    let get = method == Method::GET || method == Method::HEAD;
    match (segs, method) {
        (["sharedCalendars"], _) if get => shared_list(state, account).await,
        (["sharedCalendars"], &Method::POST) => shared_add(state, actor, account, body).await,
        (["sharedCalendars"], _) => method_not_allowed("GET, POST"),
        (["sharedCalendars", address], &Method::DELETE) => shared_remove(state, account, address).await,
        (["sharedCalendars", _], _) => method_not_allowed("DELETE"),
        (["calendars", id, "calendarPermissions"], _) if get => permissions(state, account, id).await,
        (["calendars", id, "calendarPermissions"], &Method::POST) => grant(state, actor, account, id, None, body).await,
        (["calendars", _, "calendarPermissions"], _) => method_not_allowed("GET, POST"),
        (["calendars", id, "calendarPermissions", address], _) if get => one(state, account, id, address).await,
        (["calendars", id, "calendarPermissions", address], &Method::PATCH) => grant(state, actor, account, id, Some(address), body).await,
        (["calendars", id, "calendarPermissions", address], &Method::DELETE) => revoke(state, actor, account, id, address).await,
        (["calendars", _, "calendarPermissions", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

fn denied() -> Response {
    error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "Only the owner of the mailbox can share its calendars.")
}

fn is_default(f: &Folder) -> bool {
    f.role.0 == Some(FolderRole::Calendar)
}

async fn entries(state: &AppState, account: &Account, f: &Folder) -> Result<Vec<Value>, Response> {
    let mut out = Vec::new();
    for ace in state.store.folder_acl(f.id).await.map_err(store_error)? {
        // `IsPrincipalInteresting`: internal users; the default and anonymous entries are no one in particular.
        let Trustee::Account(id) = ace.trustee else { continue };
        if id == account.id {
            continue;
        }
        let Ok(user) = state.store.account(id).await else { continue };
        let Some(role) = Role::of(ace.rights, is_default(f)) else { continue };
        out.push(permission_json(&user, role, f));
    }
    out.sort_by(|a, b| a["emailAddress"]["name"].as_str().cmp(&b["emailAddress"]["name"].as_str()));
    Ok(out)
}

fn permission_json(user: &Account, role: Role, f: &Folder) -> Value {
    json!({
        "id": user.primary_address,
        "isRemovable": true,
        "isInsideOrganization": true,
        "role": role.name(),
        "allowedRoles": Role::allowed(is_default(f)),
        "emailAddress": { "name": user.display_name, "address": user.primary_address },
    })
}

/// `GET /me/calendars/{id}/calendarPermissions`.
async fn permissions(state: &AppState, account: &Account, id: &str) -> Response {
    let f = tri!(find_calendar(state, account, Some(id)).await);
    ok_json(json!({ "value": tri!(entries(state, account, &f).await) }))
}

async fn one(state: &AppState, account: &Account, id: &str, address: &str) -> Response {
    let f = tri!(find_calendar(state, account, Some(id)).await);
    let address = decode(address);
    match tri!(entries(state, account, &f).await).into_iter().find(|e| e["id"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(&address))) {
        Some(v) => ok_json(v),
        None => error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The calendar is not shared with this person."),
    }
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

/// The mailbox account an address names (a person or a mailbox of this server, not a public folder).
async fn person(state: &AppState, address: &str) -> Result<Account, Response> {
    let snap = ex_http::directory(state).snapshot().await.map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached."))?;
    let found = snap.account_for_address(address).and_then(|id| snap.account(id)).filter(|a| a.kind != ex_store::AccountKind::Public);
    match found {
        Some(a) => state.store.account(a.id).await.map_err(store_error),
        None => Err(error(StatusCode::NOT_FOUND, "ErrorMailRecipientNotFound", "The person was not found in the organization.")),
    }
}

/// `POST .../calendarPermissions` `{emailAddress:{address}, role}` shares the calendar; `PATCH .../{address}` `{role}` changes it.
async fn grant(state: &AppState, actor: &Account, account: &Account, id: &str, address: Option<&str>, body: Body) -> Response {
    if actor.id != account.id {
        return denied();
    }
    let o = tri!(json_body(body, MAX_BODY).await);
    let f = tri!(find_calendar(state, account, Some(id)).await);
    let Some(role) = o.get("role").and_then(Value::as_str).and_then(Role::parse) else {
        return bad("ErrorInvalidRequest", "role must be freeBusyRead, limitedRead, read or write.");
    };
    if !Role::allowed(is_default(&f)).contains(&role.name()) {
        return bad("ErrorInvalidRequest", "This calendar can be shared as read or write only.");
    }
    let target = match address {
        Some(a) => decode(a),
        None => match o.get("emailAddress").and_then(|e| e.get("address")).and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty() && a.len() <= 320) {
            Some(a) => a.to_owned(),
            None => return bad("ErrorInvalidRequest", "emailAddress.address is required."),
        },
    };
    let user = tri!(person(state, &target).await);
    if user.id == account.id {
        return bad("ErrorInvalidRequest", "A calendar cannot be shared with its owner.");
    }
    // PATCH changes an entry that exists.
    if address.is_some() && !state.store.folder_acl(f.id).await.is_ok_and(|l| l.iter().any(|a| a.trustee == Trustee::Account(user.id))) {
        return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The calendar is not shared with this person.");
    }
    if let Err(e) = state.store.set_folder_ace(f.id, Trustee::Account(user.id), role.rights()).await {
        return store_error(e);
    }
    // `SendCalendarSharingInvite`: the invitation goes with every grant, so Outlook shows "Accept and view calendar".
    let sent = send_invitation(state, account, &f, &user).await;
    let mut body = permission_json(&user, role, &f);
    body["invitationSent"] = json!(sent);
    let mut r = ok_json(body);
    if address.is_none() {
        *r.status_mut() = StatusCode::CREATED;
    }
    r
}

/// `DELETE .../calendarPermissions/{address}`: stops sharing with that person.
async fn revoke(state: &AppState, actor: &Account, account: &Account, id: &str, address: &str) -> Response {
    if actor.id != account.id {
        return denied();
    }
    let f = tri!(find_calendar(state, account, Some(id)).await);
    let user = tri!(person(state, &decode(address)).await);
    match state.store.remove_folder_ace(f.id, Trustee::Account(user.id)).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(ex_store::Error::NotFound) => error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The calendar is not shared with this person."),
        Err(e) => store_error(e),
    }
}

// ------------------------------------------------------------------------------------------------ other people's calendars

async fn addresses(state: &AppState, account: &Account) -> Vec<String> {
    match state.store.get_config(account.id, SHARED_KEY).await {
        Ok(Some(Value::Array(a))) => a.into_iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    }
}

/// What a person's default calendar grants the viewer: the rights, the folder, and whether private items show.
struct Access {
    owner: Account,
    folder: Folder,
    rights: u32,
    private_ok: bool,
}

/// `view` may read events: the folder's rights say how much of the calendar the viewer has.
// The effective folder rights as `FolderPermissionContext` / `MapiFolder` evaluate them (`Snapshot::folder_access`, which
// EWS `access::folder_rights` uses for a folder of another mailbox); FullAccess and the owner have every right.
async fn access(state: &AppState, viewer: &Account, owner: Account) -> Result<Access, Response> {
    let snap = ex_http::directory(state).snapshot().await.map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached."))?;
    let folder = find_calendar(state, &owner, None).await?;
    let rights = snap.folder_access(Some(viewer.id), owner.id, folder.id, Some(FolderRole::Calendar)).rights;
    let m = snap.mailbox_access(viewer.id, owner.id);
    // `DelegateUtilities`: a delegate sees private items when the owner allowed it (the `delegates` setting EWS keeps).
    let delegate = match state.store.get_config(owner.id, "delegates").await {
        Ok(Some(v)) => v.get("users").and_then(Value::as_array).is_some_and(|u| u.iter().any(|d| d.get("id").and_then(Value::as_i64) == Some(viewer.id) && d.get("view_private").and_then(Value::as_bool) == Some(true))),
        _ => false,
    };
    Ok(Access { owner, folder, rights, private_ok: m.owner || m.full_access || delegate })
}

fn can_edit(rights: u32) -> bool {
    rights & rights::CREATE != 0 && rights & rights::EDIT_ANY != 0
}

async fn shared_list(state: &AppState, account: &Account) -> Response {
    let snap = tri!(ex_http::directory(state).snapshot().await.map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached.")));
    let mut out = Vec::new();
    for a in addresses(state, account).await {
        // A person who left, or who stopped sharing, stays listed (the client shows the error of its schedule).
        let name = snap.account_for_address(&a).and_then(|id| snap.account(id)).map(|x| x.display_name.clone()).unwrap_or_else(|| a.clone());
        let mut v = json!({ "id": a, "name": name, "owner": { "name": name, "address": a }, "canEdit": false, "isShared": true, "role": "freeBusyRead", "detail": "schedule", "canViewPrivateItems": false });
        if let Ok(owner) = person(state, &a).await
            && let Ok(acc) = access(state, account, owner).await
        {
            let full = acc.rights == rights::ALL;
            // `read` is the Reviewer level and up: the events themselves; below it the viewer has free/busy only.
            let role = if full || can_edit(acc.rights) { Some(Role::Write) } else { Role::of(acc.rights, true) };
            v["role"] = json!(role.map_or("freeBusyRead", Role::name));
            v["detail"] = json!(if acc.rights & rights::READ_ANY != 0 { "events" } else { "schedule" });
            v["canEdit"] = json!(can_edit(acc.rights));
            v["canViewPrivateItems"] = json!(acc.private_ok);
        }
        out.push(v);
    }
    ok_json(json!({ "value": out }))
}

/// `POST /me/sharedCalendars` `{address}`: keeps the calendar of another person in the list. The person must be in the
/// organization and have shared at least their free/busy time with the user (`FreeBusyPermission.DetermineAllowedAccess`).
async fn shared_add(state: &AppState, actor: &Account, account: &Account, body: Body) -> Response {
    if actor.id != account.id {
        return denied();
    }
    let o = tri!(json_body(body, MAX_BODY).await);
    let Some(address) = o.get("address").and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty() && a.len() <= 320) else {
        return bad("ErrorInvalidRequest", "address is required.");
    };
    let snap = tri!(ex_http::directory(state).snapshot().await.map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached.")));
    let (id, _, _) = match crate::schedule::resolve(&snap, account, address, state).await {
        Ok(v) => v,
        Err((code, msg)) => return error(StatusCode::FORBIDDEN, code, msg),
    };
    if id == account.id {
        return bad("ErrorInvalidRequest", "This is your own calendar.");
    }
    let Some(target) = snap.account(id) else { return bad("ErrorInvalidRequest", "The person was not found.") };
    let list = addresses(state, account).await;
    let canonical = target.address.to_ascii_lowercase();
    if !list.iter().any(|a| a.eq_ignore_ascii_case(&canonical)) {
        if list.len() >= MAX_SHARED {
            return bad("ErrorInvalidRequest", "The list of calendars is full.");
        }
        let added = state.store.update_config(account.id, SHARED_KEY, |current| {
            let mut list = current.and_then(|v| v.as_array().cloned()).unwrap_or_default();
            if !list.iter().any(|a| a.as_str().is_some_and(|a| a.eq_ignore_ascii_case(&canonical))) && list.len() < MAX_SHARED {
                list.push(json!(canonical));
            }
            Ok(Some(Some(Value::Array(list))))
        });
        if let Err(e) = added.await {
            return store_error(e);
        }
    }
    let mut r = ok_json(json!({ "id": canonical, "name": target.display_name, "owner": { "name": target.display_name, "address": canonical }, "canEdit": false, "isShared": true }));
    *r.status_mut() = StatusCode::CREATED;
    r
}

async fn shared_remove(state: &AppState, account: &Account, address: &str) -> Response {
    let address = decode(address);
    if !addresses(state, account).await.iter().any(|a| a.eq_ignore_ascii_case(&address)) {
        return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The calendar is not in the list.");
    }
    let removed = state.store.update_config(account.id, SHARED_KEY, |current| {
        let mut list = current.and_then(|v| v.as_array().cloned()).unwrap_or_default();
        list.retain(|a| !a.as_str().is_some_and(|a| a.eq_ignore_ascii_case(&address)));
        Ok(Some(Some(Value::Array(list))))
    });
    match removed.await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => store_error(e),
    }
}

// ------------------------------------------------------------------------------------------------ mail folder permissions

// `/me/mailFolders/{id}/permissions`: the folder's permission table, the one `Add-MailboxFolderPermission`, EWS
// `GetFolder`/`UpdateFolder` `PermissionSet` and MAPI's `PR_ACL_TABLE` read and write (`ex_store::folder_acl`), so
// Outlook and /owa/ see what is set here. 365's "Sharing and permissions" dialog of a mail folder is Outlook's folder
// permissions page: a permission level (Owner, Publishing editor, Editor, Publishing author, Author, Nonediting author,
// Reviewer, Contributor, None, Custom) and, for Custom, the check boxes Folder owner, Folder contact, Folder visible,
// Create items, Create subfolders and the Read / Edit / Delete choices (locale-consolidated owa.consolidated.mail.runtime.m
// keys `ACER9`, `jtUswc`, `KEJcbc`, `cmEB$c`, `oACpd`, `C6oGYd`, `JazDEe`, `VJm70c`).

const LEVELS: [(&str, &str, u32); 9] = [
    ("owner", "owner", rights::ROLE_OWNER),
    ("publishingEditor", "publishingeditor", rights::ROLE_PUBLISHING_EDITOR),
    ("editor", "editor", rights::ROLE_EDITOR),
    ("publishingAuthor", "publishingauthor", rights::ROLE_PUBLISHING_AUTHOR),
    ("author", "author", rights::ROLE_AUTHOR),
    ("nonEditingAuthor", "noneditingauthor", rights::ROLE_NONEDITING_AUTHOR),
    ("reviewer", "reviewer", rights::ROLE_REVIEWER),
    ("contributor", "contributor", rights::ROLE_CONTRIBUTOR),
    ("none", "none", 0),
];

/// Bits of a mail folder's permission that the dialog edits. Free/busy bits belong to calendars.
const MAIL_BITS: u32 = rights::READ_ANY
    | rights::CREATE
    | rights::EDIT_OWNED
    | rights::DELETE_OWNED
    | rights::EDIT_ANY
    | rights::DELETE_ANY
    | rights::CREATE_SUBFOLDER
    | rights::OWNER
    | rights::CONTACT
    | rights::VISIBLE;

fn level_name(r: u32) -> &'static str {
    let m = r & MAIL_BITS;
    if m & !(rights::CONTACT | rights::VISIBLE) == 0 {
        return "none";
    }
    LEVELS.iter().find(|(_, _, v)| *v == m).map_or("custom", |(n, _, _)| n)
}

fn rights_json(r: u32) -> Value {
    let has = |b: u32| r & b != 0;
    json!({
        "folderOwner": has(rights::OWNER),
        "folderContact": has(rights::CONTACT),
        "folderVisible": has(rights::VISIBLE),
        "createItems": has(rights::CREATE),
        "createSubfolders": has(rights::CREATE_SUBFOLDER),
        "read": if has(rights::READ_ANY) { "fullDetails" } else { "none" },
        "edit": if has(rights::EDIT_ANY) { "all" } else if has(rights::EDIT_OWNED) { "own" } else { "none" },
        "delete": if has(rights::DELETE_ANY) { "all" } else if has(rights::DELETE_OWNED) { "own" } else { "none" },
    })
}

/// The rights a custom `rights` object names. Absent members are off; an unknown value is refused.
fn rights_from(o: &Value) -> Result<u32, Response> {
    let flag = |k: &str, b: u32| -> Result<u32, Response> {
        match o.get(k) {
            None | Some(Value::Null) => Ok(0),
            Some(Value::Bool(v)) => Ok(if *v { b } else { 0 }),
            Some(_) => Err(bad("ErrorInvalidRequest", &format!("rights.{k} must be true or false."))),
        }
    };
    let pick = |k: &str, own: u32, all: u32, all_names: &[&str]| -> Result<u32, Response> {
        match o.get(k) {
            None | Some(Value::Null) => Ok(0),
            Some(Value::String(s)) if s == "none" => Ok(0),
            Some(Value::String(s)) if s == "own" => Ok(own),
            // "All" includes the owned items, as EWS's `All` does (`EditItems`/`DeleteItems`).
            Some(Value::String(s)) if s == all_names[0] => Ok(all | own),
            _ => Err(bad("ErrorInvalidRequest", &format!("rights.{k} is not valid."))),
        }
    };
    let read = match o.get("read") {
        None | Some(Value::Null) => 0,
        Some(Value::String(s)) if s == "none" => 0,
        Some(Value::String(s)) if s == "fullDetails" => rights::READ_ANY,
        _ => return Err(bad("ErrorInvalidRequest", "rights.read is not valid.")),
    };
    Ok(read
        | flag("folderOwner", rights::OWNER)?
        | flag("folderContact", rights::CONTACT)?
        | flag("folderVisible", rights::VISIBLE)?
        | flag("createItems", rights::CREATE)?
        | flag("createSubfolders", rights::CREATE_SUBFOLDER)?
        | pick("edit", rights::EDIT_OWNED, rights::EDIT_ANY, &["all"])?
        | pick("delete", rights::DELETE_OWNED, rights::DELETE_ANY, &["all"])?)
}

fn mail_denied() -> Response {
    error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "Only the owner of the mailbox can change who has access to its folders.")
}

fn mail_folder_missing() -> Response {
    error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder does not exist.")
}

/// A listed mail folder of the account (or the top of the information store, "Top of Information Store").
async fn mail_folder(state: &AppState, account: &Account, id: &str) -> Result<Folder, Response> {
    let tree = crate::api::tree(state, account).await?;
    tree.find(id).cloned().ok_or_else(mail_folder_missing)
}

/// How a trustee is named in the API: the address of a person, `group:{id}`, `default` or `anonymous`.
fn trustee_id(t: Trustee, user: Option<&Account>) -> String {
    match t {
        Trustee::Account(_) => user.map(|u| u.primary_address.clone()).unwrap_or_default(),
        Trustee::Group(id) => format!("group:{id}"),
        // a folder ACL never holds a contact (it owns groups only)
        Trustee::Contact(id) => format!("contact:{id}"),
        Trustee::Default => "default".into(),
        Trustee::Anonymous => "anonymous".into(),
    }
}

async fn mail_entry(state: &AppState, owner: &Account, ace: &ex_store::FolderAce) -> Option<Value> {
    let r = ace.rights;
    let (kind, name, address, removable) = match ace.trustee {
        Trustee::Account(id) if id == owner.id => return None,
        Trustee::Contact(_) => return None,
        Trustee::Account(id) => {
            let u = state.store.account(id).await.ok()?;
            ("user", u.display_name.clone(), Some(u.primary_address.clone()), true)
        }
        Trustee::Group(id) => {
            let g = state.store.group(id).await.ok()?;
            ("group", g.display_name.clone(), g.address.clone(), true)
        }
        // 365 shows these two as "Default" and "Anonymous"; they can be changed but not removed.
        Trustee::Default => ("default", "Default".into(), None, false),
        Trustee::Anonymous => ("anonymous", "Anonymous".into(), None, false),
    };
    let id = match ace.trustee {
        Trustee::Account(_) => address.clone().unwrap_or_default(),
        t => trustee_id(t, None),
    };
    Some(json!({
        "id": id,
        "kind": kind,
        "isRemovable": removable,
        "isInsideOrganization": true,
        "role": level_name(r),
        "rights": rights_json(r),
        "emailAddress": { "name": name, "address": address },
    }))
}

async fn mail_entries(state: &AppState, owner: &Account, f: &Folder) -> Result<Vec<Value>, Response> {
    let mut out = Vec::new();
    let mut acl = state.store.folder_acl(f.id).await.map_err(store_error)?;
    for t in [Trustee::Default, Trustee::Anonymous] {
        if !acl.iter().any(|a| a.trustee == t) {
            acl.push(ex_store::FolderAce { folder_id: f.id, trustee: t, rights: 0 });
        }
    }
    for ace in acl {
        out.extend(mail_entry(state, owner, &ace).await);
    }
    // Default and Anonymous first (as Outlook lists them), then people by name.
    let rank = |v: &Value| match v["kind"].as_str() {
        Some("default") => 0,
        Some("anonymous") => 1,
        _ => 2,
    };
    out.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a["emailAddress"]["name"].as_str().map(str::to_lowercase).cmp(&b["emailAddress"]["name"].as_str().map(str::to_lowercase))));
    Ok(out)
}

/// The trustee a path id or an `emailAddress.address` names.
async fn mail_trustee(state: &AppState, owner: &Account, id: &str) -> Result<Trustee, Response> {
    match id.to_ascii_lowercase().as_str() {
        "default" => return Ok(Trustee::Default),
        "anonymous" => return Ok(Trustee::Anonymous),
        _ => {}
    }
    if let Some(g) = id.strip_prefix("group:") {
        let gid: i64 = g.parse().map_err(|_| bad("ErrorInvalidRequest", "The group is not valid."))?;
        state.store.group(gid).await.map_err(|_| error(StatusCode::NOT_FOUND, "ErrorMailRecipientNotFound", "The group was not found in the organization."))?;
        return Ok(Trustee::Group(gid));
    }
    let user = person(state, id).await?;
    if user.id == owner.id {
        return Err(bad("ErrorInvalidRequest", "The owner of the mailbox always has full access to its folders."));
    }
    Ok(Trustee::Account(user.id))
}

/// The rights of a request body: a named level, or `custom` with a `rights` object.
fn mail_rights(o: &serde_json::Map<String, Value>) -> Result<u32, Response> {
    let Some(role) = o.get("role").and_then(Value::as_str) else {
        return Err(bad("ErrorInvalidRequest", "role is required."));
    };
    if role == "custom" {
        let Some(r) = o.get("rights").filter(|r| r.is_object()) else {
            return Err(bad("ErrorInvalidRequest", "rights is required for a custom level."));
        };
        return rights_from(r);
    }
    LEVELS.iter().find(|(n, _, _)| *n == role).map(|(_, _, v)| *v).ok_or_else(|| bad("ErrorInvalidRequest", "role is not a permission level of a mail folder."))
}

/// `segs`: the path after `mailFolders/{id}/permissions`.
pub async fn mail_folder_route(state: &AppState, actor: &Account, account: &Account, id: &str, segs: &[&str], method: &Method, body: Body) -> Response {
    let get = method == Method::GET || method == Method::HEAD;
    match (segs, method) {
        ([], _) if get => mail_list(state, account, id).await,
        ([], &Method::POST) => mail_grant(state, actor, account, id, None, body).await,
        ([], _) => method_not_allowed("GET, POST"),
        ([who], _) if get => mail_one(state, account, id, who).await,
        ([who], &Method::PATCH) => mail_grant(state, actor, account, id, Some(who), body).await,
        ([who], &Method::DELETE) => mail_revoke(state, actor, account, id, who).await,
        ([_], _) => method_not_allowed("GET, PATCH, DELETE"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

// ------------------------------------------------------------------------------------------------ events of a shared calendar

const MAX_EVENT_BODY: usize = 1024 * 1024;

fn no_access() -> Response {
    error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "You don't have permission to do this in this calendar.")
}

fn need(a: &Access, bit: u32) -> Result<(), Response> {
    if a.rights & bit == bit { Ok(()) } else { Err(no_access()) }
}

/// What a viewer without the right to see private items gets of one: the time and "Private appointment".
// A private item (Sensitivity private) of another person's calendar shows no subject, location, body or attendees to
// a viewer who is neither the owner, FullAccess nor a delegate allowed to see private items (`ViewPrivateItems`).
fn mask_private(v: &mut Value) {
    if v.get("sensitivity").and_then(Value::as_str) != Some("private") {
        return;
    }
    v["subject"] = json!("Private appointment");
    v["bodyPreview"] = json!("");
    v["body"] = json!({ "contentType": "text", "content": "" });
    v["location"] = json!({ "displayName": "", "locationType": "default" });
    v["attendees"] = json!([]);
    v["categories"] = json!([]);
    v["hasAttachments"] = json!(false);
}

/// The answer of a calendar function with private events masked and paging links pointing at the shared calendar.
async fn shaped(r: Response, a: &Access, address: &str) -> Response {
    if r.status() != StatusCode::OK {
        return r;
    }
    let (parts, body) = r.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024 * 1024).await else { return error(StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError", "The answer is too large.") };
    let Ok(mut v) = serde_json::from_slice::<Value>(&bytes) else { return Response::from_parts(parts, Body::from(bytes)) };
    if !a.private_ok {
        match v.get_mut("value").and_then(Value::as_array_mut) {
            Some(list) => list.iter_mut().for_each(mask_private),
            None => mask_private(&mut v),
        }
    }
    if let Some(l) = v.get("@odata.nextLink").and_then(Value::as_str) {
        let to = format!("/me/sharedCalendars/{}/calendarView", percent_encoding::utf8_percent_encode(address, percent_encoding::NON_ALPHANUMERIC));
        v["@odata.nextLink"] = json!(l.replacen("/me/calendarView", &to, 1));
    }
    let mut out = ok_json(v);
    for (k, val) in parts.headers.iter() {
        if k.as_str() == "preference-applied" {
            out.headers_mut().insert(k.clone(), val.clone());
        }
    }
    out
}

/// The event `id` when it is one of this calendar (a series or an occurrence of one), and its sensitivity.
async fn event_in(state: &AppState, a: &Access, id: &str) -> Result<ex_pim::CalendarItem, Response> {
    let gone = || error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The specified object was not found in the store.");
    let (item_id, _) = crate::event::parse_event_id(id).ok_or_else(gone)?;
    let item = state.store.item(a.owner.id, item_id).await.map_err(|_| gone())?;
    if item.folder_id != a.folder.id {
        return Err(gone());
    }
    Ok(ex_pim::CalendarItem::from_props(&item.props))
}

/// `GET .../sharedCalendars/{address}/calendarView|events...`, `POST .../events`, `GET|PATCH|DELETE .../events/{id}`: the events
/// of the default calendar of `address`, by the rights its folder grants `viewer`. The mailbox owner's free/busy rules
/// (`getSchedule`) stay for a viewer with less than Reviewer rights, who gets 403 here.
// Folder rights per operation as the store checks them for another mailbox's folder (EWS `access::require`): READ_ANY to read,
// CREATE to add, EDIT_ANY to change, DELETE_ANY to delete; private items per `ViewPrivateItems`; the messages of a meeting go out
// as the mailbox, so they need SendAs like the owner's own meeting changes (`mailboxes::require_send_as`).
#[allow(clippy::too_many_arguments)]
pub async fn events(state: &AppState, viewer: &Account, address: &str, rest: &[&str], method: &Method, query: &str, out: &crate::event::OutZone, body: Body) -> Response {
    let get = method == Method::GET || method == Method::HEAD;
    let owner = tri!(person(state, &decode(address)).await);
    if owner.id == viewer.id {
        return bad("ErrorInvalidRequest", "This is your own calendar.");
    }
    let canonical = owner.primary_address.clone();
    let a = tri!(access(state, viewer, owner).await);
    match (rest, method) {
        (["calendarView"], _) if get => {
            tri!(need(&a, rights::READ_ANY));
            let r = crate::calendar::view(state, &a.owner, None, query, out).await;
            shaped(r, &a, &canonical).await
        }
        (["events", id], _) if get => {
            tri!(need(&a, rights::READ_ANY));
            tri!(event_in(state, &a, id).await);
            let r = crate::calendar::get_event(state, &a.owner, id, out).await;
            shaped(r, &a, &canonical).await
        }
        (["events"], &Method::POST) => {
            tri!(need(&a, rights::CREATE));
            let Ok(bytes) = axum::body::to_bytes(body, MAX_EVENT_BODY).await else { return error(StatusCode::PAYLOAD_TOO_LARGE, "RequestTooLarge", "Request body too large.") };
            let with_people = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| v.get("attendees").and_then(Value::as_array).map(|l| !l.is_empty())).unwrap_or(false);
            if with_people {
                tri!(crate::mailboxes::require_send_as(state, viewer, &a.owner).await);
            }
            let r = crate::calendar::create(state, &a.owner, Some(&a.folder.id.to_string()), Body::from(bytes), out).await;
            shaped(r, &a, &canonical).await
        }
        (["events", id], &Method::PATCH) | (["events", id], &Method::DELETE) => {
            let delete = method == Method::DELETE;
            tri!(need(&a, if delete { rights::DELETE_ANY } else { rights::EDIT_ANY }));
            let cal = tri!(event_in(state, &a, id).await);
            if cal.sensitivity == ex_pim::Sensitivity::Private && !a.private_ok {
                return no_access();
            }
            if cal.is_meeting || !cal.attendees.is_empty() {
                tri!(crate::mailboxes::require_send_as(state, viewer, &a.owner).await);
            }
            if delete {
                return crate::calendar::delete(state, &a.owner, id).await;
            }
            let Ok(bytes) = axum::body::to_bytes(body, MAX_EVENT_BODY).await else { return error(StatusCode::PAYLOAD_TOO_LARGE, "RequestTooLarge", "Request body too large.") };
            let r = crate::calendar::patch(state, &a.owner, id, Body::from(bytes), out).await;
            shaped(r, &a, &canonical).await
        }
        (["calendarView"], _) => method_not_allowed("GET"),
        (["events"], _) => method_not_allowed("POST"),
        (["events", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

/// `GET .../permissions`: `value` plus the choices the dialog offers.
async fn mail_list(state: &AppState, account: &Account, id: &str) -> Response {
    let f = tri!(mail_folder(state, account, id).await);
    ok_json(json!({
        "value": tri!(mail_entries(state, account, &f).await),
        "allowedRoles": LEVELS.iter().map(|(n, _, _)| *n).chain(["custom"]).collect::<Vec<_>>(),
    }))
}

async fn mail_one(state: &AppState, account: &Account, id: &str, who: &str) -> Response {
    let f = tri!(mail_folder(state, account, id).await);
    let who = decode(who);
    match tri!(mail_entries(state, account, &f).await).into_iter().find(|e| e["id"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(&who))) {
        Some(v) => ok_json(v),
        None => error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder is not shared with this person."),
    }
}

/// `POST .../permissions` `{emailAddress:{address}, role, rights?}` and `PATCH .../permissions/{id}` `{role, rights?}`.
async fn mail_grant(state: &AppState, actor: &Account, account: &Account, id: &str, who: Option<&str>, body: Body) -> Response {
    if actor.id != account.id {
        return mail_denied();
    }
    let o = tri!(json_body(body, MAX_BODY).await);
    let f = tri!(mail_folder(state, account, id).await);
    let r = tri!(mail_rights(&o));
    let target = match who {
        Some(w) => decode(w),
        None => match o.get("emailAddress").and_then(|e| e.get("address")).and_then(Value::as_str).map(str::trim).filter(|a| !a.is_empty() && a.len() <= 320) {
            Some(a) => a.to_owned(),
            None => return bad("ErrorInvalidRequest", "emailAddress.address is required."),
        },
    };
    let t = tri!(mail_trustee(state, account, &target).await);
    let acl = tri!(state.store.folder_acl(f.id).await.map_err(store_error));
    let exists = acl.iter().any(|a| a.trustee == t);
    if who.is_some() && !exists && !matches!(t, Trustee::Default | Trustee::Anonymous) {
        return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder is not shared with this person.");
    }
    if who.is_none() && exists {
        return error(StatusCode::CONFLICT, "ErrorInvalidRequest", "This person already has permissions on the folder. Change them instead.");
    }
    // Outlook's `MAPI_E_TOO_BIG`-style bound: a table that is not bigger than any client shows.
    if !exists && acl.len() >= MAX_ACL {
        return bad("ErrorInvalidRequest", "The folder has too many permission entries.");
    }
    if let Err(e) = state.store.set_folder_ace(f.id, t, r).await {
        return store_error(e);
    }
    let ace = ex_store::FolderAce { folder_id: f.id, trustee: t, rights: r };
    let Some(v) = mail_entry(state, account, &ace).await else { return bad("ErrorInvalidRequest", "The entry is not valid.") };
    let mut resp = ok_json(v);
    if who.is_none() {
        *resp.status_mut() = StatusCode::CREATED;
    }
    resp
}

/// Most entries one folder's table takes from this client.
const MAX_ACL: usize = 500;

/// `DELETE .../permissions/{id}`. The Default and Anonymous entries stay (their rights go to "None" instead).
async fn mail_revoke(state: &AppState, actor: &Account, account: &Account, id: &str, who: &str) -> Response {
    if actor.id != account.id {
        return mail_denied();
    }
    let f = tri!(mail_folder(state, account, id).await);
    let t = tri!(mail_trustee(state, account, &decode(who)).await);
    if matches!(t, Trustee::Default | Trustee::Anonymous) {
        return bad("ErrorInvalidRequest", "The Default and Anonymous entries cannot be removed; set their permission level to None.");
    }
    match state.store.remove_folder_ace(f.id, t).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(ex_store::Error::NotFound) => error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder is not shared with this person."),
        Err(e) => store_error(e),
    }
}

// ------------------------------------------------------------------------------------------------ sharing invitation

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A header value with non-ASCII text as an RFC 2047 encoded word.
fn header_text(s: &str) -> String {
    use base64::Engine;
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    if s.is_ascii() { s } else { format!("=?utf-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(s)) }
}

fn wrapped(data: &[u8]) -> String {
    use base64::Engine;
    let b = base64::engine::general_purpose::STANDARD.encode(data);
    b.as_bytes().chunks(76).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("\r\n")
}

/// `sharing_metadata.xml` of an invitation to an internal recipient (provider `ms-exchange-internal`).
fn metadata_xml(state: &AppState, owner: &Account, f: &Folder, recipient: &str) -> String {
    let identity = ex_rules::ids::MailboxIdentity::new(owner.id, &owner.primary_address, &owner.display_name, &state.config.hostname);
    let hex = |b: Vec<u8>| b.iter().map(|x| format!("{x:02X}")).collect::<String>();
    let folder_id = hex(identity.folder_entry_id(ex_rules::ids::fid_for_folder_row(f.id)));
    let mailbox_id = hex(identity.store_entry_id());
    let initiator = hex(identity.address_book_entry_id());
    let title = if is_default(f) { String::new() } else { format!("<Title>{}</Title>", esc(&f.display_name)) };
    format!(
        "<?xml version=\"1.0\"?><SharingMessage xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns=\"http://schemas.microsoft.com/sharing/2008\"><DataType>calendar</DataType><Initiator><Name>{}</Name><SmtpAddress>{}</SmtpAddress><EntryId>{initiator}</EntryId></Initiator><Invitation>{title}<Providers><Provider Type=\"ms-exchange-internal\" TargetRecipients=\"{}\"><FolderId xmlns=\"http://schemas.microsoft.com/exchange/sharing/2008\">{folder_id}</FolderId><MailboxId xmlns=\"http://schemas.microsoft.com/exchange/sharing/2008\">{mailbox_id}</MailboxId></Provider></Providers></Invitation></SharingMessage>",
        esc(&owner.display_name),
        esc(&owner.primary_address),
        esc(recipient)
    )
}

/// The invitation message: class IPM.Sharing (`Content-Class: Sharing`), the text of `ClientStrings.SharingInvitation` (en-US) and
/// the `sharing_metadata.xml` attachment Outlook reads to offer "Accept and view calendar".
fn invitation_mime(state: &AppState, owner: &Account, f: &Folder, to: &Account) -> Vec<u8> {
    let who = format!("{} ({})", owner.display_name, owner.primary_address);
    let first = if is_default(f) { format!("{who} has invited you to view his or her Microsoft Exchange Calendar.") } else { format!("{who} has invited you to view his or her '{}' Calendar.", f.display_name) };
    let text = format!("{first}\r\n\r\nFor instructions on how to view shared folders on Exchange, see the following article:\r\n\r\nhttp://go.microsoft.com/fwlink/?LinkId=57561\r\n");
    let xml = metadata_xml(state, owner, f, &to.primary_address);
    let subject = format!("{} has shared '{}' with you", owner.display_name, f.display_name);
    let domain = owner.primary_address.rsplit_once('@').map_or("localhost", |(_, d)| d).to_owned();
    let boundary = format!("_000_{}_", uuid::Uuid::new_v4().simple());
    let name = |a: &Account| format!("\"{}\" <{}>", header_text(&a.display_name).replace(['"', '\\'], ""), a.primary_address);
    let mut m = String::new();
    m.push_str(&format!(
        "From: {}\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: <{}@{domain}>\r\nMIME-Version: 1.0\r\nContent-Class: Sharing\r\n\
         x-sharing-provider-guid: {{0006F0AE-0000-0000-C000-000000000046}}\r\nx-sharing-provider-name: Microsoft Exchange\r\nx-sharing-provider-url: http://www.microsoft.com/exchange/\r\n\
         x-sharing-instance-guid: {{{}}}\r\nContent-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n",
        name(owner),
        name(to),
        header_text(&subject),
        chrono::Utc::now().to_rfc2822(),
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().to_string().to_ascii_uppercase(),
    ));
    m.push_str(&format!("--{boundary}\r\nContent-Type: text/plain; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n", wrapped(text.as_bytes())));
    m.push_str(&format!(
        "--{boundary}\r\nContent-Type: application/x-sharing-metadata-xml; name=\"sharing_metadata.xml\"\r\nContent-Disposition: attachment; filename=\"sharing_metadata.xml\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--{boundary}--\r\n",
        wrapped(xml.as_bytes())
    ));
    m.into_bytes()
}

/// Sends the sharing invitation of `f` from its owner to `to` and files the copy in Sent Items.
async fn send_invitation(state: &AppState, owner: &Account, f: &Folder, to: &Account) -> bool {
    let raw = invitation_mime(state, owner, f, to);
    if state.store.check_send_quota(owner.id).await.is_err() {
        return false;
    }
    match ex_smtp::submit(state, owner, &raw, &[]).await {
        Ok(sent) => {
            if let Ok(folder) = state.store.folder_by_role(owner.id, FolderRole::SentItems).await {
                let _ = state.store.append_message(owner.id, folder.id, &sent, ex_store::Flags::SEEN, &[], None).await;
            }
            true
        }
        Err(e) => {
            tracing::info!(user = %owner.primary_address, error = %e, "web mail: sharing invitation not sent");
            false
        }
    }
}
