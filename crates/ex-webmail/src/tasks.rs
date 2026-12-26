//! `/me/todo/lists`, `/me/todo/lists/{id}/tasks` and `/me/todo/tasks`: the Exchange tasks of the mailbox shaped like
//! Microsoft Graph's `todoTaskList` and `todoTask`, for the To Do app of the client.
//!
//! A list is the Tasks folder (`wellknownListName` `defaultList`) or one of its subfolders (`none`); the virtual list
//! `flagged` (`flaggedEmails`) holds the messages with a follow-up flag. Tasks are the typed tasks of `ex-pim` that
//! EWS, OWA, ActiveSync and MAPI share (status in `ewsStatus`, percent in `ewsPercentComplete`, like EWS writes them),
//! so Outlook and /owa/ see the same data. Completing a recurring task goes through EWS's `taskrec::complete` (the
//! completed one-off copy and the advance of the master). Every call is scoped by the session's account.
//!
//! Dates are the instants of the task (Exchange keeps task dates as UTC midnights); `dueDateTime` and
//! `startDateTime` are answered as `{dateTime, timeZone:"UTC"}`. A recurrence is read and set through the simple
//! `repeat` field (`daily`, `weekly`, `monthly`, `yearly`, every 1 unit, anchored on the due date); other patterns other
//! clients made are kept untouched and answered as `repeat: "custom"`.

use crate::api::{self, error, method_not_allowed, ok_json, store_error};
use crate::calendar::json_body;
use crate::event::{self, bad};
use crate::messages;
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{Datelike, Duration, Utc};
use ex_http::AppState;
use ex_pim::{Importance, PimAttachment, Recurrence, RecurrencePattern, RecurrenceRange, Task, Weekday};
use ex_store::followup::FollowUp;

use ex_store::{Account, Flags, Folder, FolderRole, Item, ListQuery, NewItem};
use serde_json::{Map, Value, json};

const MAX_BODY: usize = 256 << 10;
const MAX_NOTES: usize = 128 << 10;
const MAX_TITLE: usize = 255;
const MAX_LIST_NAME: usize = 256;
const DEFAULT_TOP: usize = 500;
const MAX_TOP: usize = 1000;
/// Most tasks read from one folder, most flagged messages listed.
const MAX_SCAN: i64 = 5000;
const MAX_FLAGGED: usize = 500;
/// Id of the virtual list of flagged messages.
const FLAGGED: &str = "flagged";

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

pub fn claims(segs: &[&str]) -> bool {
    segs.first() == Some(&"todo")
}

pub async fn route(state: &AppState, account: &Account, segs: &[&str], method: &Method, query: &str, body: Body) -> Response {
    let get = method == Method::GET || method == Method::HEAD;
    match (segs, method) {
        (["todo", "lists"], _) if get => lists(state, account).await,
        (["todo", "lists"], &Method::POST) => create_list(state, account, body).await,
        (["todo", "lists"], _) => method_not_allowed("GET, POST"),
        (["todo", "lists", id], &Method::PATCH) => rename_list(state, account, id, body).await,
        (["todo", "lists", id], &Method::DELETE) => delete_list(state, account, id).await,
        (["todo", "lists", id], _) if get => one_list(state, account, id).await,
        (["todo", "lists", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        (["todo", "tasks"], _) if get => all_tasks(state, account, query).await,
        (["todo", "tasks"], _) => method_not_allowed("GET"),
        (["todo", "lists", id, "tasks"], _) if get => list_tasks(state, account, id, query).await,
        (["todo", "lists", id, "tasks"], &Method::POST) => create_task(state, account, id, body).await,
        (["todo", "lists", _, "tasks"], _) => method_not_allowed("GET, POST"),
        (["todo", "lists", l, "tasks", t], _) if get => get_task(state, account, l, t).await,
        (["todo", "lists", l, "tasks", t], &Method::PATCH) => patch_task(state, account, l, t, body).await,
        (["todo", "lists", l, "tasks", t], &Method::DELETE) => delete_task(state, account, l, t).await,
        (["todo", "lists", _, "tasks", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        (["todo", "lists", l, "tasks", t, "attachments"], _) if get => list_attachments(state, account, l, t).await,
        (["todo", "lists", l, "tasks", t, "attachments"], &Method::POST) => add_attachment(state, account, l, t, body).await,
        (["todo", "lists", _, "tasks", _, "attachments"], _) => method_not_allowed("GET, POST"),
        (["todo", "lists", l, "tasks", t, "attachments", a], _) if get => one_attachment(state, account, l, t, a, false).await,
        (["todo", "lists", l, "tasks", t, "attachments", a, "$value"], _) if get => one_attachment(state, account, l, t, a, true).await,
        (["todo", "lists", _, "tasks", _, "attachments", _], _) | (["todo", "lists", _, "tasks", _, "attachments", _, "$value"], _) => method_not_allowed("GET"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

fn not_found(what: &str) -> Response {
    error(StatusCode::NOT_FOUND, "ErrorItemNotFound", &format!("The {what} does not exist."))
}

fn mutation_error(e: ex_store::Error) -> Response {
    match e {
        ex_store::Error::NotFound => not_found("object"),
        ex_store::Error::QuotaExceeded(_) => error(StatusCode::INSUFFICIENT_STORAGE, "ErrorQuotaExceeded", "The mailbox is over its quota."),
        e => store_error(e),
    }
}

// ---------------------------------------------------------------------------------------------- lists

/// The task folders: the Tasks folder and the folders below it (not hidden, not special, not in Deleted Items).
async fn task_folders(state: &AppState, account: &Account) -> Result<Vec<Folder>, Response> {
    let all = state.store.folders(account.id).await.map_err(store_error)?;
    let root = all.iter().find(|f| f.role.0 == Some(FolderRole::Tasks)).map(|f| f.id);
    let under = |f: &Folder| {
        let mut cur = Some(f);
        let mut hops = 0;
        while let Some(c) = cur {
            if Some(c.id) == root {
                return true;
            }
            hops += 1;
            if hops > 64 {
                return false;
            }
            cur = c.parent_id.and_then(|p| all.iter().find(|x| x.id == p));
        }
        false
    };
    let mut out: Vec<Folder> = all.iter().filter(|f| !f.deleted && !f.hidden && f.special.is_none() && under(f)).cloned().collect();
    out.sort_by_key(|f| (f.role.0 != Some(FolderRole::Tasks), f.display_name.to_lowercase(), f.id));
    Ok(out)
}

async fn find_list(state: &AppState, account: &Account, id: &str) -> Result<Folder, Response> {
    let all = task_folders(state, account).await?;
    let found = match id {
        "tasks" | "defaultList" => all.into_iter().find(|f| f.role.0 == Some(FolderRole::Tasks)),
        id => id.parse::<i64>().ok().and_then(|n| all.into_iter().find(|f| f.id == n)),
    };
    found.ok_or_else(|| not_found("task list"))
}

fn is_task_item(item: &Item) -> bool {
    item.blob.is_none() && !item.flags.contains(Flags::ASSOCIATED) && item.item_class.to_ascii_lowercase().starts_with("ipm.task")
}

async fn folder_tasks(state: &AppState, account: &Account, f: &Folder) -> Result<Vec<Item>, Response> {
    let items = state.store.items_page(account.id, f.id, 0, MAX_SCAN).await.map_err(store_error)?;
    Ok(items.into_iter().filter(is_task_item).collect())
}

async fn flagged_rows(state: &AppState, account: &Account) -> Result<Vec<(i64, i64, String, chrono::DateTime<Utc>, bool)>, Response> {
    let folders = state.store.folders(account.id).await.map_err(store_error)?;
    let mut out = Vec::new();
    for f in folders.iter().filter(|f| api::is_listed(f) && !matches!(f.role.0, Some(FolderRole::DeletedItems | FolderRole::JunkEmail | FolderRole::Drafts))) {
        let q = ListQuery { flagged: true, subject: true, ..Default::default() };
        let rows = state.store.list_rows(account.id, f.id, q, &[]).await.map_err(store_error)?;
        for r in rows {
            if r.has_content && r.item_class.to_ascii_lowercase().starts_with("ipm.note") && Flags(r.flags).contains(Flags::FLAGGED) {
                out.push((r.id, f.id, r.subject, r.received_at, Flags(r.flags).contains(Flags::SEEN)));
            }
        }
        if out.len() >= MAX_FLAGGED {
            break;
        }
    }
    out.sort_by(|a, b| b.3.cmp(&a.3).then(b.0.cmp(&a.0)));
    out.truncate(MAX_FLAGGED);
    Ok(out)
}

fn list_json(f: &Folder, open: usize) -> Value {
    let default = f.role.0 == Some(FolderRole::Tasks);
    json!({
        "id": f.id.to_string(),
        "displayName": f.display_name,
        "wellknownListName": if default { "defaultList" } else { "none" },
        "isOwner": true,
        "isShared": false,
        "openTaskCount": open,
        "parentFolderId": f.parent_id.map(|p| p.to_string()),
    })
}

fn flagged_list_json(open: usize) -> Value {
    json!({ "id": FLAGGED, "displayName": "Flagged email", "wellknownListName": "flaggedEmails", "isOwner": true, "isShared": false, "openTaskCount": open })
}

async fn lists(state: &AppState, account: &Account) -> Response {
    let folders = tri!(task_folders(state, account).await);
    let mut value = Vec::new();
    for f in &folders {
        let open = tri!(folder_tasks(state, account, f).await).iter().filter(|i| !Task::from_props(&i.props).complete).count();
        value.push(list_json(f, open));
    }
    let flagged = tri!(flagged_rows(state, account).await).len();
    value.push(flagged_list_json(flagged));
    ok_json(json!({ "value": value }))
}

async fn one_list(state: &AppState, account: &Account, id: &str) -> Response {
    if id == FLAGGED {
        return ok_json(flagged_list_json(tri!(flagged_rows(state, account).await).len()));
    }
    let f = tri!(find_list(state, account, id).await);
    let open = tri!(folder_tasks(state, account, &f).await).iter().filter(|i| !Task::from_props(&i.props).complete).count();
    ok_json(list_json(&f, open))
}

fn list_name(o: &Map<String, Value>) -> Result<String, Response> {
    let name = o.get("displayName").and_then(Value::as_str).map(str::trim).unwrap_or("");
    if name.is_empty() {
        return Err(bad("ErrorInvalidPropertyValue", "displayName is required."));
    }
    if name.chars().count() > MAX_LIST_NAME || name.chars().any(char::is_control) {
        return Err(bad("ErrorInvalidPropertyValue", "The list name is not valid."));
    }
    Ok(name.to_owned())
}

async fn name_taken(state: &AppState, account: &Account, parent: i64, name: &str, except: Option<i64>) -> Result<bool, Response> {
    let all = state.store.folders(account.id).await.map_err(store_error)?;
    let lower = name.to_lowercase();
    Ok(all.iter().any(|f| f.parent_id == Some(parent) && Some(f.id) != except && !f.deleted && f.display_name.to_lowercase() == lower))
}

fn exists() -> Response {
    error(StatusCode::CONFLICT, "ErrorFolderExists", "A list with this name already exists.")
}

/// `POST /me/todo/lists`: a new subfolder of Tasks.
async fn create_list(state: &AppState, account: &Account, body: Body) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    let name = tri!(list_name(&o));
    let root = tri!(find_list(state, account, "tasks").await);
    if tri!(name_taken(state, account, root.id, &name, None).await) {
        return exists();
    }
    match state.store.create_folder(account.id, root.id, &name, "IPF.Task").await {
        Ok(f) => {
            let mut r = ok_json(list_json(&f, 0));
            *r.status_mut() = StatusCode::CREATED;
            r
        }
        Err(ex_store::Error::Conflict(_)) => exists(),
        Err(e) => mutation_error(e),
    }
}

/// A list the user made: not the Tasks folder itself.
fn user_list(f: &Folder) -> bool {
    f.role.0.is_none() && !f.is_protected()
}

async fn rename_list(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    let name = tri!(list_name(&o));
    let f = tri!(find_list(state, account, id).await);
    if !user_list(&f) {
        return error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "The default list can't be renamed.");
    }
    if f.display_name != name {
        if tri!(name_taken(state, account, f.parent_id.unwrap_or_default(), &name, Some(f.id)).await) {
            return exists();
        }
        match state.store.update_folder(account.id, f.id, Some(&name), None).await {
            Ok(n) => return ok_json(list_json(&n, tri!(folder_tasks(state, account, &n).await).iter().filter(|i| !Task::from_props(&i.props).complete).count())),
            Err(e) => return mutation_error(e),
        }
    }
    ok_json(list_json(&f, 0))
}

/// `DELETE`: into Deleted Items (the list and its tasks), as deleting a folder does.
async fn delete_list(state: &AppState, account: &Account, id: &str) -> Response {
    let f = tri!(find_list(state, account, id).await);
    if !user_list(&f) {
        return error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "The default list can't be deleted.");
    }
    let deleted = state.store.folder_by_role(account.id, FolderRole::DeletedItems).await;
    let moved = match deleted {
        Ok(d) => state.store.update_folder(account.id, f.id, None, Some(d.id)).await.is_ok(),
        Err(_) => false,
    };
    if !moved && let Err(e) = state.store.delete_folder(account.id, f.id).await {
        return mutation_error(e);
    }
    StatusCode::NO_CONTENT.into_response()
}

// ---------------------------------------------------------------------------------------------- tasks

fn dtz(t: chrono::DateTime<Utc>) -> Value {
    json!({ "dateTime": format!("{}.0000000", t.format("%Y-%m-%dT%H:%M:%S")), "timeZone": "UTC" })
}

fn status_name(t: &Task) -> &'static str {
    if t.complete {
        return "completed";
    }
    match t.extra.get("ewsStatus").and_then(Value::as_str) {
        Some("InProgress") => "inProgress",
        Some("WaitingOnOthers" | "WaitingOnSomeoneElse") => "waitingOnOthers",
        Some("Deferred") => "deferred",
        _ => "notStarted",
    }
}

fn importance_name(i: Importance) -> &'static str {
    match i {
        Importance::Low => "low",
        Importance::Normal => "normal",
        Importance::High => "high",
    }
}

fn repeat_name(r: &Option<Recurrence>) -> Value {
    match r {
        None => Value::Null,
        Some(r) if r.interval == 1 && r.range == RecurrenceRange::NoEnd => match r.pattern {
            RecurrencePattern::Daily => json!("daily"),
            RecurrencePattern::Weekly { ref days } if days.len() == 1 => json!("weekly"),
            RecurrencePattern::MonthlyByDate { .. } => json!("monthly"),
            RecurrencePattern::YearlyByDate { .. } => json!("yearly"),
            _ => json!("custom"),
        },
        Some(_) => json!("custom"),
    }
}

fn task_json(item: &Item, list: &str, t: &Task) -> Value {
    let body = t.body.as_ref();
    let mut v = json!({
        "id": item.id.to_string(),
        "listId": list,
        "title": item.subject,
        "body": { "content": body.map(|b| b.text.clone()).unwrap_or_default(), "contentType": if body.is_some_and(|b| b.kind == ex_pim::BodyKind::Html) { "html" } else { "text" } },
        "importance": importance_name(t.importance),
        "status": status_name(t),
        "isReminderOn": t.reminder.is_some() && !t.reminder_off,
        "categories": t.categories,
        "createdDateTime": event::utc_text(item.received_at),
        "isRecurring": t.recurrence.is_some(),
        "repeat": repeat_name(&t.recurrence),
        "hasAttachments": !t.attachments.is_empty(),
    });
    for (k, d) in [("dueDateTime", t.due), ("startDateTime", t.start), ("reminderDateTime", t.reminder), ("completedDateTime", t.completed_at.filter(|_| t.complete))] {
        if let Some(d) = d {
            v[k] = dtz(d);
        }
    }
    v
}

fn flagged_json(id: i64, folder: i64, subject: &str, received: chrono::DateTime<Utc>, complete: bool) -> Value {
    json!({
        "id": id.to_string(),
        "listId": FLAGGED,
        "title": subject,
        "body": { "content": "", "contentType": "text" },
        "importance": "normal",
        "status": if complete { "completed" } else { "notStarted" },
        "isReminderOn": false,
        "categories": [],
        "createdDateTime": event::utc_text(received),
        "isRecurring": false,
        "repeat": Value::Null,
        "linkedResources": [{ "externalId": id.to_string(), "applicationName": "exmail", "displayName": subject, "parentFolderId": folder.to_string() }],
    })
}

fn paged(mut all: Vec<Value>, path: &str, query: &str) -> Response {
    let (top, skip) = tri!(api::paging_with(query, DEFAULT_TOP, MAX_TOP));
    let total = all.len();
    let value: Vec<Value> = all.drain(..).skip(skip).take(top).collect();
    let mut body = json!({ "@odata.count": total, "value": value });
    if skip + top < total {
        body["@odata.nextLink"] = json!(format!("/mail/api/v1/me/{path}?$top={top}&$skip={}", skip + top));
    }
    ok_json(body)
}

async fn tasks_of(state: &AppState, account: &Account, f: &Folder) -> Result<Vec<Value>, Response> {
    Ok(tri_vec(folder_tasks(state, account, f).await?, &f.id.to_string()))
}

fn tri_vec(items: Vec<Item>, list: &str) -> Vec<Value> {
    items.iter().map(|i| task_json(i, list, &Task::from_props(&i.props))).collect()
}

async fn list_tasks(state: &AppState, account: &Account, id: &str, query: &str) -> Response {
    if id == FLAGGED {
        let rows = tri!(flagged_rows(state, account).await);
        return paged(rows.iter().map(|r| flagged_json(r.0, r.1, &r.2, r.3, false)).collect(), "todo/lists/flagged/tasks", query);
    }
    let f = tri!(find_list(state, account, id).await);
    let all = tri!(tasks_of(state, account, &f).await);
    paged(all, &format!("todo/lists/{}/tasks", f.id), query)
}

/// `GET /me/todo/tasks`: the tasks of every list (the client's Important and Planned views), not the flagged messages.
async fn all_tasks(state: &AppState, account: &Account, query: &str) -> Response {
    let mut all = Vec::new();
    for f in tri!(task_folders(state, account).await) {
        all.extend(tri!(tasks_of(state, account, &f).await));
    }
    paged(all, "todo/tasks", query)
}

async fn load(state: &AppState, account: &Account, list: &str, id: &str) -> Result<(Item, Folder), Response> {
    let f = find_list(state, account, list).await?;
    let n = id.parse::<i64>().ok().filter(|n| *n > 0 && id.len() <= 20).ok_or_else(|| not_found("task"))?;
    let item = match state.store.item(account.id, n).await {
        Ok(i) => i,
        Err(ex_store::Error::NotFound) => return Err(not_found("task")),
        Err(e) => return Err(store_error(e)),
    };
    if !is_task_item(&item) || item.folder_id != f.id {
        return Err(not_found("task"));
    }
    Ok((item, f))
}

/// A flagged message of the mailbox that the client lists (not a draft, not in Deleted Items or Junk).
async fn load_flagged(state: &AppState, account: &Account, id: &str) -> Result<Item, Response> {
    let n = id.parse::<i64>().ok().filter(|n| *n > 0 && id.len() <= 20).ok_or_else(|| not_found("task"))?;
    let item = match state.store.item(account.id, n).await {
        Ok(i) => i,
        Err(ex_store::Error::NotFound) => return Err(not_found("task")),
        Err(e) => return Err(store_error(e)),
    };
    let tree = api::tree(state, account).await?;
    let listed = tree.listed.iter().any(|f| f.id == item.folder_id);
    if !listed || item.flags.contains(Flags::ASSOCIATED) || !item.item_class.to_ascii_lowercase().starts_with("ipm.note") || item.flags.follow_up_status() == ex_store::followup::NOT_FLAGGED {
        return Err(not_found("task"));
    }
    Ok(item)
}

async fn get_task(state: &AppState, account: &Account, list: &str, id: &str) -> Response {
    if list == FLAGGED {
        let i = tri!(load_flagged(state, account, id).await);
        return ok_json(flagged_json(i.id, i.folder_id, &i.subject, i.received_at, i.flags.follow_up_status() == ex_store::followup::COMPLETE));
    }
    let (item, f) = tri!(load(state, account, list, id).await);
    ok_json(task_json(&item, &f.id.to_string(), &Task::from_props(&item.props)))
}

fn text_of<'a>(o: &'a Map<String, Value>, k: &str, max: usize) -> Result<Option<&'a str>, Response> {
    match o.get(k) {
        None => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max => Ok(Some(s.as_str())),
        Some(Value::Null) => Ok(Some("")),
        Some(Value::String(_)) => Err(bad("ErrorPropertyValidationFailure", &format!("{k} is too long."))),
        Some(_) => Err(bad("ErrorPropertyValidationFailure", &format!("{k} must be a string."))),
    }
}

/// Date-time field: absent keeps, null clears.
fn date_of(o: &Map<String, Value>, k: &str) -> Result<Option<Option<chrono::DateTime<Utc>>>, Response> {
    match o.get(k) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(v) => Ok(Some(Some(event::parse_dtz(v, k)?.0))),
    }
}

fn complete_as_single(t: &mut Task, at: chrono::DateTime<Utc>) {
    t.complete = true;
    t.completed_at = Some(at);
    t.extra.insert("ewsStatus".into(), json!("Completed"));
    t.extra.insert("ewsPercentComplete".into(), json!(100));
    t.extra.remove("ewsFlagStatus");
    t.reminder_off = true;
}

fn set_repeat(t: &mut Task, v: &Value) -> Result<(), Response> {
    let name = match v {
        Value::Null => None,
        Value::String(s) => Some(s.as_str()),
        _ => return Err(bad("ErrorPropertyValidationFailure", "repeat must be a string.")),
    };
    let Some(name) = name.filter(|n| !n.is_empty() && *n != "none") else {
        t.recurrence = None;
        t.regenerate = false;
        return Ok(());
    };
    if name == "custom" {
        // Another client's pattern: kept as it is.
        return Ok(());
    }
    let Some(anchor) = t.due.or(t.start) else {
        return Err(bad("ErrorTaskRecurrenceNeedsDate", "A repeating task needs a due date."));
    };
    let pattern = match name {
        "daily" => RecurrencePattern::Daily,
        "weekly" => RecurrencePattern::Weekly {
            days: vec![match anchor.weekday() {
                chrono::Weekday::Mon => Weekday::Monday,
                chrono::Weekday::Tue => Weekday::Tuesday,
                chrono::Weekday::Wed => Weekday::Wednesday,
                chrono::Weekday::Thu => Weekday::Thursday,
                chrono::Weekday::Fri => Weekday::Friday,
                chrono::Weekday::Sat => Weekday::Saturday,
                chrono::Weekday::Sun => Weekday::Sunday,
            }],
        },
        "monthly" => RecurrencePattern::MonthlyByDate { day: anchor.day() as u8 },
        "yearly" => RecurrencePattern::YearlyByDate { month: anchor.month() as u8, day: anchor.day() as u8 },
        _ => return Err(bad("ErrorPropertyValidationFailure", "repeat must be daily, weekly, monthly or yearly.")),
    };
    t.recurrence = Some(Recurrence { pattern, interval: 1, range: RecurrenceRange::NoEnd, first_day_of_week: None });
    t.regenerate = false;
    Ok(())
}

/// Applies a Graph `todoTask` object to `t`.
fn apply(t: &mut Task, subject: &mut String, o: &Map<String, Value>) -> Result<(), Response> {
    if let Some(s) = text_of(o, "title", MAX_TITLE)? {
        let s = s.trim();
        if s.is_empty() {
            return Err(bad("ErrorPropertyValidationFailure", "A task needs a title."));
        }
        *subject = s.to_owned();
    }
    if let Some(b) = o.get("body") {
        t.body = event::parse_body(b, MAX_NOTES)?;
    }
    if let Some(s) = text_of(o, "importance", 16)? {
        t.importance = match s {
            "low" => Importance::Low,
            "normal" | "" => Importance::Normal,
            "high" => Importance::High,
            _ => return Err(bad("ErrorPropertyValidationFailure", "importance must be low, normal or high.")),
        };
    }
    let (start, due) = (date_of(o, "startDateTime")?, date_of(o, "dueDateTime")?);
    if let Some(d) = due {
        t.due = d;
        t.extra.remove("local_due_date");
        if d.is_none() {
            t.start = None;
        }
    }
    if let Some(s) = start {
        t.start = s;
        t.extra.remove("local_start_date");
    }
    if let (Some(s), Some(d)) = (t.start, t.due)
        && s > d
    {
        t.start = Some(d);
    }
    if let Some(r) = date_of(o, "reminderDateTime")? {
        t.reminder = r;
        t.reminder_off = false;
    }
    match o.get("isReminderOn") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(false)) => t.reminder = None,
        Some(Value::Bool(true)) => {
            if t.reminder.is_none() {
                t.reminder = t.due.or_else(|| Some(Utc::now() + Duration::hours(1)));
            }
            t.reminder_off = false;
        }
        Some(_) => return Err(bad("ErrorPropertyValidationFailure", "isReminderOn must be true or false.")),
    }
    if let Some(Value::Array(a)) = o.get("categories") {
        if a.len() > 50 {
            return Err(bad("ErrorPropertyValidationFailure", "At most 50 categories."));
        }
        let mut v: Vec<String> = Vec::new();
        for x in a {
            let s = x.as_str().filter(|s| s.chars().count() <= event::MAX_TEXT).ok_or_else(|| bad("ErrorPropertyValidationFailure", "categories must be a list of strings."))?.trim();
            if !s.is_empty() && !v.iter().any(|y| y.eq_ignore_ascii_case(s)) {
                v.push(s.to_owned());
            }
        }
        t.categories = v;
    } else if matches!(o.get("categories"), Some(Value::Null)) {
        t.categories.clear();
    }
    if let Some(s) = text_of(o, "status", 24)? {
        match s {
            "completed" => {
                if !t.complete {
                    complete_as_single(t, Utc::now());
                }
            }
            "notStarted" | "inProgress" | "waitingOnOthers" | "deferred" => {
                let ews = match s {
                    "notStarted" => "NotStarted",
                    "inProgress" => "InProgress",
                    "waitingOnOthers" => "WaitingOnOthers",
                    _ => "Deferred",
                };
                if t.complete || s == "notStarted" {
                    t.extra.insert("ewsPercentComplete".into(), json!(0));
                }
                t.complete = false;
                t.completed_at = None;
                t.extra.insert("ewsStatus".into(), json!(ews));
            }
            _ => return Err(bad("ErrorPropertyValidationFailure", "status is not valid.")),
        }
    }
    if let Some(r) = o.get("repeat") {
        set_repeat(t, r)?;
    } else if o.contains_key("recurrence") && o["recurrence"].is_null() {
        t.recurrence = None;
        t.regenerate = false;
    } else if t.recurrence.is_some() && due.is_some() && repeat_name(&t.recurrence).as_str().is_some_and(|n| n != "custom") {
        // The pattern follows the due date it is anchored on.
        let n = repeat_name(&t.recurrence);
        set_repeat(t, &n)?;
    }
    Ok(())
}

fn keywords_of(item: &Item, t: &Task) -> Vec<String> {
    item.keywords.iter().filter(|k| k.starts_with(['$', '\\'])).cloned().chain(t.categories.iter().cloned()).collect()
}

async fn create_task(state: &AppState, account: &Account, list: &str, body: Body) -> Response {
    if list == FLAGGED {
        return bad("ErrorInvalidOperation", "Flagged email is made of messages; flag a message to add to it.");
    }
    let o = tri!(json_body(body, MAX_BODY).await);
    let f = tri!(find_list(state, account, list).await);
    let mut t = Task::default();
    let mut subject = String::new();
    tri!(apply(&mut t, &mut subject, &o));
    if subject.is_empty() {
        return bad("ErrorPropertyValidationFailure", "A task needs a title.");
    }
    // A task made already complete (status completed) does not recur.
    let new = NewItem { item_class: ex_pim::CLASS_TASK.to_owned(), subject, props: t.to_props(), flags: Flags(0), keywords: t.categories.clone() };
    match state.store.create_item(account.id, f.id, new).await {
        Ok(item) => {
            let item = state.store.item(account.id, item.id).await.unwrap_or(item);
            let mut r = ok_json(task_json(&item, &f.id.to_string(), &Task::from_props(&item.props)));
            *r.status_mut() = StatusCode::CREATED;
            r
        }
        Err(e) => mutation_error(e),
    }
}

async fn patch_task(state: &AppState, account: &Account, list: &str, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    if list == FLAGGED {
        return patch_flagged(state, account, id, &o).await;
    }
    let (item, f) = tri!(load(state, account, list, id).await);
    let old = Task::from_props(&item.props);
    let mut t = old.clone();
    let mut subject = item.subject.clone();
    tri!(apply(&mut t, &mut subject, &o));
    // Completing a recurring task leaves a completed copy and advances the master.
    let done = ex_ews::complete_task(&old, &t, Utc::now());
    let result = match done {
        Some(c) => {
            let master = state.store.update_props(account.id, item.id, &subject, &c.master.to_props()).await;
            match (master, c.one_off) {
                (Ok(m), Some(one)) => {
                    let kw = keywords_of(&m, &one);
                    let created = state.store.create_item(account.id, m.folder_id, NewItem { item_class: m.item_class.clone(), subject: subject.clone(), props: one.to_props(), flags: m.flags, keywords: kw }).await;
                    created.map(|_| (m, c.master))
                }
                (Ok(m), None) => Ok((m, c.master)),
                (Err(e), _) => Err(e),
            }
        }
        None => state.store.update_props(account.id, item.id, &subject, &t.to_props()).await.map(|i| (i, t.clone())),
    };
    let (mut updated, stored) = match result {
        Ok(r) => r,
        Err(e) => return mutation_error(e),
    };
    if stored.categories != old.categories {
        let kw = keywords_of(&updated, &stored);
        updated = match state.store.set_flags(account.id, updated.id, updated.flags, Some(&kw)).await {
            Ok(i) => i,
            Err(e) => return mutation_error(e),
        };
    }
    let answer = state.store.item(account.id, updated.id).await.unwrap_or(updated);
    ok_json(task_json(&answer, &f.id.to_string(), &Task::from_props(&answer.props)))
}

/// A flagged message: `status` completed marks the flag complete, notStarted flags it again.
async fn patch_flagged(state: &AppState, account: &Account, id: &str, o: &Map<String, Value>) -> Response {
    let item = tri!(load_flagged(state, account, id).await);
    let fol = match o.get("status").and_then(Value::as_str) {
        None => None,
        Some("completed") => Some(FollowUp::Complete { time: Some(Utc::now()) }),
        Some("notStarted") => Some(FollowUp::Flagged { start: None, due: None }),
        Some(_) => return bad("ErrorPropertyValidationFailure", "status must be completed or notStarted."),
    };
    let mut fields = Map::new();
    if let Some(f) = fol {
        let status = if matches!(f, FollowUp::Complete { .. }) { "complete" } else { "flagged" };
        fields.insert("flag".into(), json!({ "flagStatus": status }));
    }
    let fields = tri!(messages::flag_fields(&fields));
    let item = tri!(messages::apply_flags(state, account, item, fields).await);
    ok_json(flagged_json(item.id, item.folder_id, &item.subject, item.received_at, item.flags.follow_up_status() == ex_store::followup::COMPLETE))
}

async fn delete_task(state: &AppState, account: &Account, list: &str, id: &str) -> Response {
    if list == FLAGGED {
        // Removing a message from Flagged email clears its flag; the message stays.
        let item = tri!(load_flagged(state, account, id).await);
        let fields = tri!(messages::flag_fields(json!({ "flag": { "flagStatus": "notFlagged" } }).as_object().unwrap_or(&Map::new())));
        tri!(messages::apply_flags(state, account, item, fields).await);
        return StatusCode::NO_CONTENT.into_response();
    }
    let (item, _) = tri!(load(state, account, list, id).await);
    match ex_assist::calendar::to_deleted(&state.store, account.id, &item).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => mutation_error(e),
    }
}

// ---- attachments of a task (Graph `taskFileAttachment`) ----
//
// "Create task" from a message (webmail/src/mail/messageExtras.tsx) attaches the message as an `.eml` (message/rfc822) the
// way Outlook's drag of a message onto Tasks does (the message travels with the task

/// Largest attachment (decoded) and most attachments of a task, and the most they hold together.
const MAX_ATTACH_BYTES: usize = 8 << 20;
const MAX_ATTACH_TOTAL: usize = 16 << 20;
const MAX_ATTACHMENTS: usize = 20;
const MAX_ATTACH_NAME: usize = 255;

fn attachment_json(a: &PimAttachment, with_bytes: bool) -> Value {
    let mut v = json!({
        "@odata.type": "#microsoft.graph.taskFileAttachment",
        "id": a.id,
        "name": a.name,
        "contentType": a.content_type,
        "size": a.size,
        "isInline": a.inline,
    });
    if with_bytes {
        v["contentBytes"] = json!(a.data);
    }
    v
}

async fn list_attachments(state: &AppState, account: &Account, list: &str, id: &str) -> Response {
    if list == FLAGGED {
        return ok_json(json!({ "value": [] }));
    }
    let (item, _) = tri!(load(state, account, list, id).await);
    let t = Task::from_props(&item.props);
    ok_json(json!({ "value": t.attachments.iter().map(|a| attachment_json(a, false)).collect::<Vec<_>>() }))
}

async fn one_attachment(state: &AppState, account: &Account, list: &str, id: &str, aid: &str, raw: bool) -> Response {
    use base64::Engine as _;
    if list == FLAGGED {
        return not_found("attachment");
    }
    let (item, _) = tri!(load(state, account, list, id).await);
    let t = Task::from_props(&item.props);
    let Some(a) = t.attachments.iter().find(|a| a.id == aid) else { return not_found("attachment") };
    if !raw {
        return ok_json(attachment_json(a, true));
    }
    let Ok(data) = base64::engine::general_purpose::STANDARD.decode(a.data.trim()) else { return not_found("attachment") };
    let mut r = Response::new(Body::from(data));
    let ct = if a.content_type.bytes().all(|b| b.is_ascii_alphanumeric() || b"/.+-".contains(&b)) { a.content_type.as_str() } else { "application/octet-stream" };
    let h = r.headers_mut();
    h.insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_str(ct).unwrap_or(axum::http::HeaderValue::from_static("application/octet-stream")));
    if let Ok(v) = axum::http::HeaderValue::from_str(&messages::content_disposition(&a.name)) {
        h.insert(axum::http::header::CONTENT_DISPOSITION, v);
    }
    h.insert(axum::http::header::CONTENT_SECURITY_POLICY, axum::http::HeaderValue::from_static("sandbox; default-src 'none'"));
    r
}

async fn add_attachment(state: &AppState, account: &Account, list: &str, id: &str, body: Body) -> Response {
    use base64::Engine as _;
    if list == FLAGGED {
        return bad("ErrorInvalidOperation", "Flagged email is made of messages; it has no attachments.");
    }
    let o = tri!(json_body(body, MAX_ATTACH_BYTES / 3 * 4 + (8 << 10)).await);
    let (item, _) = tri!(load(state, account, list, id).await);
    if let Some(t) = o.get("@odata.type").and_then(Value::as_str)
        && !t.eq_ignore_ascii_case("#microsoft.graph.taskFileAttachment")
        && !t.eq_ignore_ascii_case("#microsoft.graph.fileAttachment")
    {
        return bad("ErrorInvalidPropertyValue", "Only file attachments are supported.");
    }
    let name = o.get("name").and_then(Value::as_str).unwrap_or_default().trim();
    let name: String = name.chars().filter(|c| !c.is_control() && !matches!(c, '/' | '\\' | '"')).take(MAX_ATTACH_NAME).collect();
    let name = if name.is_empty() { "attachment".to_owned() } else { name };
    let ct = o.get("contentType").and_then(Value::as_str).unwrap_or_default().trim().to_ascii_lowercase();
    let token = |s: &str| !s.is_empty() && s.len() <= 127 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b));
    let content_type = match ct.split_once('/') {
        Some((a, b)) if token(a) && token(b) => ct.clone(),
        _ => "application/octet-stream".to_owned(),
    };
    let Some(b64) = o.get("contentBytes").and_then(Value::as_str) else { return bad("ErrorInvalidPropertyValue", "contentBytes is required.") };
    let b64 = b64.trim();
    if b64.len() / 4 * 3 > MAX_ATTACH_BYTES {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "ErrorAttachmentSizeLimitExceeded", "The attachment is too large.");
    }
    let Ok(data) = base64::engine::general_purpose::STANDARD.decode(b64) else { return bad("ErrorInvalidPropertyValue", "contentBytes is not valid base64.") };
    let mut t = Task::from_props(&item.props);
    let total: u64 = t.attachments.iter().map(|a| a.size).sum();
    if t.attachments.len() >= MAX_ATTACHMENTS || total + data.len() as u64 > MAX_ATTACH_TOTAL as u64 {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "ErrorAttachmentSizeLimitExceeded", "The task holds as many attachments as it can.");
    }
    // The id follows the attachment: one above the highest numeric id the task has.
    let next = t.attachments.iter().filter_map(|a| a.id.parse::<u64>().ok()).max().unwrap_or(0) + 1;
    let att = PimAttachment { id: next.to_string(), name, content_type, content_id: None, inline: false, size: data.len() as u64, data: b64.to_owned() };
    t.attachments.push(att.clone());
    match state.store.update_props(account.id, item.id, &item.subject, &t.to_props()).await {
        Ok(_) => {
            let mut r = ok_json(attachment_json(&att, false));
            *r.status_mut() = StatusCode::CREATED;
            r
        }
        Err(e) => mutation_error(e),
    }
}
