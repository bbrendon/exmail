//! `/me/calendars`, `/me/calendarView`, `/me/events`: the calendars of the mailbox, shaped like Microsoft Graph's
//! `calendar` and `event` resources (internal to our client; no promise of Graph compatibility).
//!
//! Every call is scoped by the session's account. An event is reachable only while it is a calendar item of a
//! calendar folder the client lists (visible `IPF.Appointment` folders).
//!
//! Meetings go through `ex-assist` exactly like EWS's CreateItem / UpdateItem / DeleteItem and its response objects:
//! `organizer::on_create` / `on_update` / `on_update_occurrence` prepare the item and the iTIP messages, the item is
//! stored, then the messages go out through the transport (`ex_smtp::assist::SmtpHost`; a room answers within the
//! call, so its response must find the stored meeting); `respond::respond` answers, `organizer::cancel_item`,
//! `on_delete` and `on_delete_occurrence` cancel. Send modes are OWA's: invitations and cancellations to all
//! attendees with a copy in Sent Items; an edit sends an update only when it changes what the attendees see.

use crate::api::{self, error, method_not_allowed, ok_json, store_error};
use crate::event::{self, OutZone, Shape, bad};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Duration, Utc};
use ex_assist::{
    Host, MailboxInfo,
    organizer::{self, Send},
    respond::{self, Answer, Disposition},
};
use ex_cal::{Occurrence, Series};
use ex_http::AppState;
use ex_pim::{CalendarItem, ResponseStatus};
use ex_store::{Account, Flags, Folder, FolderRole, Item, NewItem};
use serde_json::{Map, Value, json};

/// Largest event body (JSON with the HTML body).
const MAX_BODY: usize = 1 << 20;
/// Largest response body (`comment`).
const MAX_COMMENT: usize = 64 << 10;
/// Longest calendar view (EWS `GetUserAvailability` allows 62 days as well).
pub(crate) const MAX_WINDOW_DAYS: i64 = 62;
/// Most occurrences one view expands; more is an error (`ErrorResultSetTooBig`), the client asks for a shorter window.
const MAX_INSTANCES: usize = 2000;
/// `$top` default and ceiling of a list of events.
const DEFAULT_TOP: usize = 100;
const MAX_TOP: usize = 1000;
/// Most calendar items a list of events reads.
const MAX_ITEMS: usize = 50_000;
/// A search of events (`GET /me/events?$search=..`): its longest window, longest text and most results.
const SEARCH_WINDOW_DAYS: i64 = 366;
const MAX_SEARCH: usize = 255;
const MAX_SEARCH_RESULTS: usize = 500;

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

/// Requests under `/me/` this module serves: `segs` is the path after `me`.
pub fn claims(segs: &[&str]) -> bool {
    matches!(segs.first(), Some(&("calendars" | "calendar" | "calendarView" | "events" | "findMeetingTimes" | "sharedCalendars")))
}

/// `actor`: the signed-in user; `account`: the mailbox whose calendar this is.
#[allow(clippy::too_many_arguments)]
pub async fn route(state: &AppState, actor: &Account, account: &Account, segs: &[&str], method: &Method, headers: &HeaderMap, query: &str, body: Body) -> Response {
    let out = event::prefer_zone(headers);
    let get = method == Method::GET || method == Method::HEAD;
    // A change to an event may send meeting messages as the mailbox.
    if !get && matches!(segs, ["events", ..] | ["calendar", "events", ..] | ["calendars", _, "events", ..]) {
        tri!(crate::mailboxes::require_send_as(state, actor, account).await);
    }
    let r = match (segs, method) {
        // The events of a calendar another person shared, by the rights they gave (`sharing::events`).
        (["sharedCalendars", address, "calendarView" | "events", ..], _) => crate::sharing::events(state, account, address, &segs[2..], method, query, &out, body).await,
        (["sharedCalendars", ..] | ["calendars", _, "calendarPermissions", ..], _) => crate::sharing::route(state, actor, account, segs, method, body).await,
        (["calendars"], _) if get => calendars(state, account).await,
        (["calendars"], &Method::POST) => create_calendar(state, actor, account, body).await,
        (["calendars"], _) => method_not_allowed("GET, POST"),
        (["calendar"], _) if get => calendar(state, account, None).await,
        (["calendars", id], _) if get => calendar(state, account, Some(id)).await,
        (["calendars", id], &Method::PATCH) => rename_calendar(state, actor, account, id, body).await,
        (["calendars", id], &Method::DELETE) => delete_calendar(state, actor, account, id).await,
        (["calendar"], _) => method_not_allowed("GET"),
        (["calendars", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        (["calendarView"] | ["calendar", "calendarView"], _) if get => view(state, account, None, query, &out).await,
        (["calendars", id, "calendarView"], _) if get => view(state, account, Some(id), query, &out).await,
        (["calendarView"] | ["calendar", "calendarView"] | ["calendars", _, "calendarView"], _) => method_not_allowed("GET"),
        (["events"] | ["calendar", "events"], _) if get => list(state, account, None, query, &out).await,
        (["calendars", id, "events"], _) if get => list(state, account, Some(id), query, &out).await,
        (["events"] | ["calendar", "events"], &Method::POST) => create(state, account, None, body, &out).await,
        (["calendars", id, "events"], &Method::POST) => create(state, account, Some(id), body, &out).await,
        (["events"] | ["calendar", "events"] | ["calendars", _, "events"], _) => method_not_allowed("GET, POST"),
        (["events", id], _) if get => get_event(state, account, id, &out).await,
        (["events", id], &Method::PATCH) => patch(state, account, id, body, &out).await,
        (["events", id], &Method::DELETE) => delete(state, account, id).await,
        (["events", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        (["events", id, "instances"], _) if get => instances(state, account, id, query, &out).await,
        (["events", _, "instances"], _) => method_not_allowed("GET"),
        (["events", id, action @ ("accept" | "tentativelyAccept" | "decline")], &Method::POST) => answer(state, account, id, action, body).await,
        (["events", id, "cancel"], &Method::POST) => cancel(state, account, id, body).await,
        (["events", _, "accept" | "tentativelyAccept" | "decline" | "cancel"], _) => method_not_allowed("POST"),
        // Other people's free/busy by the signed-in user's own rights, not by the opened mailbox's.
        (["calendar", "getSchedule"], &Method::POST) => crate::schedule::get_schedule(state, actor, body, &out).await,
        (["calendar", "getSchedule"], _) => method_not_allowed("POST"),
        (["findMeetingTimes"], &Method::POST) => crate::schedule::find_meeting_times(state, actor, body).await,
        (["findMeetingTimes"], _) => method_not_allowed("POST"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    };
    with_preference(r, &out)
}

fn with_preference(mut r: Response, out: &OutZone) -> Response {
    if out.applied
        && let Ok(v) = HeaderValue::from_str(&format!("outlook.timezone=\"{}\"", out.name))
    {
        r.headers_mut().insert("preference-applied", v);
    }
    r
}

pub(crate) async fn json_body(body: Body, max: usize) -> Result<Map<String, Value>, Response> {
    let Ok(bytes) = axum::body::to_bytes(body, max).await else {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "RequestTooLarge", "Request body too large."));
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(o)) => Ok(o),
        _ => Err(bad("BadRequest", "Send a JSON object.")),
    }
}

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The specified object was not found in the store.")
}

fn mutation_error(e: ex_store::Error) -> Response {
    match e {
        ex_store::Error::NotFound => not_found(),
        ex_store::Error::QuotaExceeded(_) => error(StatusCode::INSUFFICIENT_STORAGE, "ErrorQuotaExceeded", "The mailbox is over its quota."),
        e => store_error(e),
    }
}

/// An `ex-assist` failure as EWS reports it (`assist_error` of ex-ews), with an HTTP status.
fn assist_error(e: ex_assist::Error) -> Response {
    match e {
        ex_assist::Error::Store(e) => mutation_error(e),
        ex_assist::Error::Invalid(code, m) => {
            let status = match code {
                "ErrorItemNotFound" => StatusCode::NOT_FOUND,
                "ErrorAccessDenied" => StatusCode::FORBIDDEN,
                _ => StatusCode::BAD_REQUEST,
            };
            error(status, code, &m)
        }
        ex_assist::Error::Send(m) => {
            tracing::info!(error = %m, "web mail meeting message not sent");
            bad("ErrorInvalidRecipients", "The meeting message could not be sent.")
        }
        ex_assist::Error::Cal(e) => {
            tracing::info!(error = %e, "web mail meeting message not built");
            bad("ErrorInvalidOperation", "The meeting message could not be built.")
        }
    }
}

/// The assistants' view of the server and the account as a mailbox (EWS: `meeting::host` / `meeting::owner`).
async fn host(state: &AppState, account: &Account) -> Result<(ex_smtp::assist::SmtpHost, MailboxInfo), Response> {
    let h = ex_smtp::assist::host(state).await.map_err(|e| {
        tracing::error!(error = %e, "directory unavailable for the web mail calendar");
        error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached.")
    })?;
    let me = h.mailbox(account.id).ok_or_else(|| bad("ErrorNonExistentMailbox", "The mailbox does not exist."))?;
    Ok((h, me))
}

// ---------------------------------------------------------------------------------------------- calendars

/// A calendar folder the client lists: visible folders of class `IPF.Appointment` (and its subclasses).
pub(crate) fn is_calendar_folder(f: &Folder) -> bool {
    !f.deleted && !f.hidden && f.special.is_none() && f.folder_class.to_ascii_lowercase().starts_with("ipf.appointment")
}

async fn calendar_folders(state: &AppState, account: &Account) -> Result<Vec<Folder>, Response> {
    let mut all: Vec<Folder> = state.store.folders(account.id).await.map_err(store_error)?.into_iter().filter(is_calendar_folder).collect();
    // The default calendar first.
    all.sort_by_key(|f| (f.role.0 != Some(FolderRole::Calendar), f.id));
    Ok(all)
}

/// A calendar by id, or the default one (`None`, or the well-known name `calendar`).
pub(crate) async fn find_calendar(state: &AppState, account: &Account, id: Option<&str>) -> Result<Folder, Response> {
    let all = calendar_folders(state, account).await?;
    let found = match id {
        None | Some("calendar") => all.into_iter().find(|f| f.role.0 == Some(FolderRole::Calendar)),
        Some(id) => id.parse::<i64>().ok().and_then(|n| all.into_iter().find(|f| f.id == n)),
    };
    found.ok_or_else(|| error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The calendar does not exist."))
}

fn calendar_json(account: &Account, f: &Folder) -> Value {
    let default = f.role.0 == Some(FolderRole::Calendar);
    json!({
        "id": f.id.to_string(),
        "name": f.display_name,
        "color": "auto",
        "hexColor": "",
        "isDefaultCalendar": default,
        "changeKey": f.modseq.to_string(),
        "canShare": true,
        "canViewPrivateItems": true,
        "canEdit": true,
        "isRemovable": !default,
        "isTallyingResponses": true,
        "allowedOnlineMeetingProviders": [],
        "defaultOnlineMeetingProvider": "none",
        "owner": { "name": account.display_name, "address": account.primary_address },
    })
}

/// `GET /me/calendars`.
async fn calendars(state: &AppState, account: &Account) -> Response {
    let all = tri!(calendar_folders(state, account).await);
    ok_json(json!({ "value": all.iter().map(|f| calendar_json(account, f)).collect::<Vec<_>>() }))
}

/// The name of a new or renamed calendar: 1 to 255 characters (a folder's display name).
fn calendar_name(o: &Map<String, Value>) -> Result<String, Response> {
    match o.get("name").and_then(Value::as_str).map(str::trim) {
        Some(n) if !n.is_empty() && n.chars().count() <= 255 && !n.contains(['\\', '/']) => Ok(n.to_owned()),
        _ => Err(bad("ErrorInvalidRequest", "name must be 1 to 255 characters and without slashes.")),
    }
}

fn not_owner() -> Response {
    error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "Only the owner of the mailbox can change its calendars.")
}

/// `POST /me/calendars` `{name}`: a new personal calendar, a folder of class `IPF.Appointment` below the Calendar folder.
async fn create_calendar(state: &AppState, actor: &Account, account: &Account, body: Body) -> Response {
    if actor.id != account.id {
        return not_owner();
    }
    let o = tri!(json_body(body, 4096).await);
    let name = tri!(calendar_name(&o));
    let parent = tri!(find_calendar(state, account, None).await);
    match state.store.create_folder(account.id, parent.id, &name, "IPF.Appointment").await {
        Ok(f) => {
            let mut r = ok_json(calendar_json(account, &f));
            *r.status_mut() = StatusCode::CREATED;
            r
        }
        Err(ex_store::Error::Conflict(_)) => error(StatusCode::CONFLICT, "ErrorFolderExists", "A calendar with this name already exists."),
        Err(e) => mutation_error(e),
    }
}

/// `PATCH /me/calendars/{id}` `{name}`: renames a personal calendar (not the default one).
async fn rename_calendar(state: &AppState, actor: &Account, account: &Account, id: &str, body: Body) -> Response {
    if actor.id != account.id {
        return not_owner();
    }
    let o = tri!(json_body(body, 4096).await);
    let name = tri!(calendar_name(&o));
    let f = tri!(find_calendar(state, account, Some(id)).await);
    if f.role.0.is_some() {
        return bad("ErrorCannotRenameDefaultFolder", "The default calendar cannot be renamed.");
    }
    match state.store.update_folder(account.id, f.id, Some(&name), None).await {
        Ok(f) => ok_json(calendar_json(account, &f)),
        Err(ex_store::Error::Conflict(_)) => error(StatusCode::CONFLICT, "ErrorFolderExists", "A calendar with this name already exists."),
        Err(e) => mutation_error(e),
    }
}

/// `DELETE /me/calendars/{id}`: removes a personal calendar and its events (not the default one).
async fn delete_calendar(state: &AppState, actor: &Account, account: &Account, id: &str) -> Response {
    if actor.id != account.id {
        return not_owner();
    }
    let f = tri!(find_calendar(state, account, Some(id)).await);
    if f.role.0.is_some() {
        return bad("ErrorCannotDeleteDefaultFolder", "The default calendar cannot be deleted.");
    }
    match state.store.delete_folder(account.id, f.id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => mutation_error(e),
    }
}

/// `GET /me/calendar`, `GET /me/calendars/{id}`.
async fn calendar(state: &AppState, account: &Account, id: Option<&str>) -> Response {
    let f = tri!(find_calendar(state, account, id).await);
    ok_json(calendar_json(account, &f))
}

// ---------------------------------------------------------------------------------------------- reading events

/// A stored event the client may address, with its calendar item and (for an occurrence id) the occurrence.
struct Loaded {
    item: Item,
    cal: CalendarItem,
    occ: Option<Occurrence>,
}

fn is_event_item(item: &Item) -> bool {
    item.blob.is_none() && !item.flags.contains(Flags::ASSOCIATED) && ex_assist::calendar::is_calendar_class(&item.item_class)
}

async fn with_modified(state: &AppState, account: &Account, item: &Item) -> CalendarItem {
    let mut c = CalendarItem::from_props(&item.props);
    c.last_modified = state.store.item_times(account.id, item.id).await.ok().map(|t| t.modified);
    c
}

async fn load(state: &AppState, account: &Account, id: &str) -> Result<Loaded, Response> {
    let (item_id, original) = event::parse_event_id(id).ok_or_else(not_found)?;
    let item = match state.store.item(account.id, item_id).await {
        Ok(i) => i,
        Err(ex_store::Error::NotFound) => return Err(not_found()),
        Err(e) => return Err(store_error(e)),
    };
    if !is_event_item(&item) {
        return Err(not_found());
    }
    let folders = calendar_folders(state, account).await?;
    if !folders.iter().any(|f| f.id == item.folder_id) {
        return Err(not_found());
    }
    let cal = with_modified(state, account, &item).await;
    let occ = match original {
        None => None,
        Some(t) => {
            if cal.recurrence.is_none() {
                return Err(not_found());
            }
            Some(Series::from_item(&cal).ok().and_then(|s| s.occurrence_at(t)).ok_or_else(not_found)?)
        }
    };
    Ok(Loaded { item, cal, occ })
}

fn loaded_json(account: &Account, l: &Loaded, out: &OutZone) -> Value {
    match &l.occ {
        Some(o) => event::event_json(account, &l.item, &l.cal, Shape::Occurrence { series: &l.cal, o }, out),
        None => event::event_json(account, &l.item, &l.cal, Shape::Item, out),
    }
}

/// `GET /me/events/{id}` (a single event, a series master or one occurrence).
pub(crate) async fn get_event(state: &AppState, account: &Account, id: &str, out: &OutZone) -> Response {
    let l = tri!(load(state, account, id).await);
    ok_json(loaded_json(account, &l, out))
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| percent_encoding::percent_decode_str(k).decode_utf8_lossy() == name).map(|(_, v)| percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().into_owned())
}

/// `startDateTime` / `endDateTime`: both required, `end` after `start`, at most [`MAX_WINDOW_DAYS`] apart.
fn window(query: &str) -> Result<(DateTime<Utc>, DateTime<Utc>, String, String), Response> {
    window_max(query, MAX_WINDOW_DAYS)
}

fn window_max(query: &str, max_days: i64) -> Result<(DateTime<Utc>, DateTime<Utc>, String, String), Response> {
    let (Some(s), Some(e)) = (query_param(query, "startDateTime"), query_param(query, "endDateTime")) else {
        return Err(bad("ErrorInvalidParameter", "startDateTime and endDateTime are required."));
    };
    let (Some(from), Some(to)) = (event::parse_instant(&s), event::parse_instant(&e)) else {
        return Err(bad("ErrorInvalidDateTime", "startDateTime and endDateTime must be ISO 8601 date-times."));
    };
    if to <= from {
        return Err(bad("ErrorInvalidParameter", "endDateTime must be after startDateTime."));
    }
    if to - from > Duration::days(max_days) {
        return Err(bad("ErrorInvalidParameter", &format!("The time window may span at most {max_days} days.")));
    }
    Ok((from, to, s, e))
}

fn too_many() -> Response {
    bad("ErrorResultSetTooBig", &format!("The window holds more than {MAX_INSTANCES} events; ask for a shorter one."))
}

fn page(path: &str, extra: &str, rows: Vec<Value>, top: usize, skip: usize) -> Response {
    let total = rows.len();
    let value: Vec<Value> = rows.into_iter().skip(skip).take(top).collect();
    let mut body = json!({ "value": value });
    if skip + top < total {
        body["@odata.nextLink"] = json!(format!("/mail/api/v1/me/{path}?{extra}$top={top}&$skip={}", skip + top));
    }
    ok_json(body)
}

fn enc(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// `GET /me/calendarView?startDateTime=..&endDateTime=..` (also of `/me/calendars/{id}`): every occurrence that meets
/// the window, recurrences expanded in their own zone, in start order.
pub(crate) async fn view(state: &AppState, account: &Account, cal_id: Option<&str>, query: &str, out: &OutZone) -> Response {
    let (from, to, s_raw, e_raw) = tri!(window(query));
    let (top, skip) = tri!(api::paging_with(query, MAX_INSTANCES, MAX_INSTANCES));
    let folder = tri!(find_calendar(state, account, cal_id).await);
    let items = match state.store.calendar_window(account.id, folder.id, from, to).await {
        Ok(i) => i,
        Err(e) => return store_error(e),
    };
    let mut rows: Vec<(DateTime<Utc>, i64, Value)> = Vec::new();
    for item in items.iter().filter(|i| is_event_item(i)) {
        let c = with_modified(state, account, item).await;
        if c.recurrence.is_some() {
            for o in ex_cal::expand_limited(&c, from, to, MAX_INSTANCES + 1) {
                rows.push((o.start, item.id, event::event_json(account, item, &c, Shape::Occurrence { series: &c, o: &o }, out)));
            }
        } else if !ex_cal::expand(&c, from, to).is_empty() {
            rows.push((c.start.unwrap_or(from), item.id, event::event_json(account, item, &c, Shape::Item, out)));
        }
        if rows.len() > MAX_INSTANCES {
            return too_many();
        }
    }
    rows.sort_by_key(|r| (r.0, r.1));
    let path = match cal_id {
        None => "calendarView".to_owned(),
        Some(_) => format!("calendars/{}/calendarView", folder.id),
    };
    page(&path, &format!("startDateTime={}&endDateTime={}&", enc(&s_raw), enc(&e_raw)), rows.into_iter().map(|r| r.2).collect(), top, skip)
}

/// `GET /me/events/{id}/instances?startDateTime=..&endDateTime=..`: the occurrences of one series in the window.
async fn instances(state: &AppState, account: &Account, id: &str, query: &str, out: &OutZone) -> Response {
    let (from, to, s_raw, e_raw) = tri!(window(query));
    let (top, skip) = tri!(api::paging_with(query, MAX_INSTANCES, MAX_INSTANCES));
    let l = tri!(load(state, account, id).await);
    if l.occ.is_some() {
        return not_found();
    }
    let rows: Vec<Value> = if l.cal.recurrence.is_some() {
        let list = ex_cal::expand_limited(&l.cal, from, to, MAX_INSTANCES + 1);
        if list.len() > MAX_INSTANCES {
            return too_many();
        }
        list.iter().map(|o| event::event_json(account, &l.item, &l.cal, Shape::Occurrence { series: &l.cal, o }, out)).collect()
    } else {
        Vec::new()
    };
    page(&format!("events/{}/instances", l.item.id), &format!("startDateTime={}&endDateTime={}&", enc(&s_raw), enc(&e_raw)), rows, top, skip)
}

/// The words of `$search` (quotes and case dropped), or None when the query has no search.
fn search_words(query: &str) -> Result<Option<Vec<String>>, Response> {
    let Some(raw) = query_param(query, "$search").or_else(|| query_param(query, "search")) else {
        return Ok(None);
    };
    let text = raw.trim().trim_matches('"').trim().to_lowercase();
    if text.chars().count() > MAX_SEARCH {
        return Err(bad("ErrorInvalidParameter", "The search text is too long."));
    }
    let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    if words.is_empty() {
        return Err(bad("ErrorInvalidParameter", "The search text is empty."));
    }
    Ok(Some(words))
}

/// `GET /me/events?$search=..&startDateTime=..&endDateTime=..`: the occurrences in the window (at most
/// [`SEARCH_WINDOW_DAYS`]) of every calendar, or of one, whose subject or location holds every word, in start order;
/// at most [`MAX_SEARCH_RESULTS`].
async fn search(state: &AppState, account: &Account, cal_id: Option<&str>, words: &[String], query: &str, out: &OutZone) -> Response {
    let (from, to, s_raw, e_raw) = tri!(window_max(query, SEARCH_WINDOW_DAYS));
    let (top, skip) = tri!(api::paging_with(query, DEFAULT_TOP, MAX_SEARCH_RESULTS));
    let folders = match cal_id {
        Some(_) => vec![tri!(find_calendar(state, account, cal_id).await)],
        None => tri!(calendar_folders(state, account).await),
    };
    let mut rows: Vec<(DateTime<Utc>, i64, Value)> = Vec::new();
    'folders: for folder in &folders {
        let items = match state.store.calendar_window(account.id, folder.id, from, to).await {
            Ok(i) => i,
            Err(e) => return store_error(e),
        };
        for item in items.iter().filter(|i| is_event_item(i)) {
            // Match on the stored subject and location first: only matches load their changed occurrences.
            let stored = CalendarItem::from_props(&item.props);
            let hay = format!("{}\n{}", stored.subject, stored.location).to_lowercase();
            if !words.iter().all(|w| hay.contains(w.as_str())) {
                continue;
            }
            let c = with_modified(state, account, item).await;
            if c.recurrence.is_some() {
                for o in ex_cal::expand_limited(&c, from, to, MAX_SEARCH_RESULTS + 1) {
                    rows.push((o.start, item.id, event::event_json(account, item, &c, Shape::Occurrence { series: &c, o: &o }, out)));
                }
            } else if !ex_cal::expand(&c, from, to).is_empty() {
                rows.push((c.start.unwrap_or(from), item.id, event::event_json(account, item, &c, Shape::Item, out)));
            }
            if rows.len() > MAX_SEARCH_RESULTS {
                break 'folders;
            }
        }
    }
    rows.sort_by_key(|r| (r.0, r.1));
    rows.truncate(MAX_SEARCH_RESULTS);
    let path = match cal_id {
        None => "events".to_owned(),
        Some(id) => format!("calendars/{}/events", enc(id)),
    };
    let q = words.join(" ");
    page(&path, &format!("$search={}&startDateTime={}&endDateTime={}&", enc(&format!("\"{q}\"")), enc(&s_raw), enc(&e_raw)), rows.into_iter().map(|r| r.2).collect(), top, skip)
}

/// `GET /me/events` (of a calendar): single events and series masters, newest start first; with `$search`, a search
/// of the occurrences in a window ([`search`]).
async fn list(state: &AppState, account: &Account, cal_id: Option<&str>, query: &str, out: &OutZone) -> Response {
    if let Some(words) = tri!(search_words(query)) {
        return search(state, account, cal_id, &words, query, out).await;
    }
    let (top, skip) = tri!(api::paging_with(query, DEFAULT_TOP, MAX_TOP));
    let folder = tri!(find_calendar(state, account, cal_id).await);
    let items = match state.store.items_page(account.id, folder.id, 0, MAX_ITEMS as i64).await {
        Ok(i) => i,
        Err(e) => return store_error(e),
    };
    let mut rows: Vec<(Option<DateTime<Utc>>, &Item)> = items.iter().filter(|i| is_event_item(i)).map(|i| (CalendarItem::from_props(&i.props).start, i)).collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.id.cmp(&a.1.id)));
    let total = rows.len();
    let mut value = Vec::new();
    for (_, item) in rows.iter().skip(skip).take(top) {
        let c = with_modified(state, account, item).await;
        value.push(event::event_json(account, item, &c, Shape::Item, out));
    }
    let mut body = json!({ "value": value });
    if skip + top < total {
        let path = match cal_id {
            None => "events".to_owned(),
            Some(_) => format!("calendars/{}/events", folder.id),
        };
        body["@odata.nextLink"] = json!(format!("/mail/api/v1/me/{path}?$top={top}&$skip={}", skip + top));
    }
    ok_json(body)
}

// ---------------------------------------------------------------------------------------------- writing events

/// Keywords of an item with new categories: the item's own system keywords stay.
fn keywords_with(item: &Item, categories: &[String]) -> Vec<String> {
    item.keywords.iter().filter(|k| k.starts_with(['$', '\\'])).cloned().chain(categories.iter().cloned()).collect()
}

async fn reread(state: &AppState, account: &Account, item: Item, out: &OutZone) -> Value {
    let item = state.store.item(account.id, item.id).await.unwrap_or(item);
    let c = with_modified(state, account, &item).await;
    event::event_json(account, &item, &c, Shape::Item, out)
}

/// `POST /me/events` (or into a calendar): a new event; with attendees a meeting whose requests go out at once.
pub(crate) async fn create(state: &AppState, account: &Account, cal_id: Option<&str>, body: Body, out: &OutZone) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    let folder = tri!(find_calendar(state, account, cal_id).await);
    let blank = CalendarItem::default();
    let mut c = CalendarItem { uid: event::new_uid(), reminder_minutes: Some(15), ..Default::default() };
    tri!(event::apply(&mut c, &o, &blank, true, false, MAX_BODY));
    let mut pending = None;
    if c.attendees.iter().any(|a| !a.email.eq_ignore_ascii_case(&account.primary_address)) {
        let (h, me) = tri!(host(state, account).await);
        let (prepared, outbox) = tri!(organizer::on_create(&me, c, Send::AllAndSaveCopy).map_err(assist_error));
        c = prepared;
        pending = Some((h, me, outbox));
    }
    let new = NewItem { item_class: ex_pim::CLASS_APPOINTMENT.to_owned(), subject: c.subject.clone(), props: c.to_props(), flags: Flags(0), keywords: c.categories.clone() };
    let item = match state.store.create_item(account.id, folder.id, new).await {
        Ok(i) => i,
        Err(e) => return mutation_error(e),
    };
    // The messages go out once the meeting is stored: a room answers within the call.
    if let Some((h, me, outbox)) = pending
        && let Err(e) = outbox.send(&h, &me, account.id).await
    {
        return assist_error(e);
    }
    let v = reread(state, account, item, out).await;
    let mut r = ok_json(v);
    *r.status_mut() = StatusCode::CREATED;
    r
}

/// `PATCH /me/events/{id}`: the series (or a single event), or one occurrence (it becomes a modified occurrence).
pub(crate) async fn patch(state: &AppState, account: &Account, id: &str, body: Body, out: &OutZone) -> Response {
    let o = tri!(json_body(body, MAX_BODY).await);
    let l = tri!(load(state, account, id).await);
    let old = l.cal.clone();
    if let Some(occ) = &l.occ {
        let before = event::occurrence_cal(&old, occ);
        let mut edited = before.clone();
        tri!(event::apply(&mut edited, &o, &before, false, true, MAX_BODY));
        let mut new = old.clone();
        new.exceptions.retain(|e| e.original_start != Some(occ.original_start));
        new.exceptions.push(old.exception_of(&edited, occ.original_start));
        new.exceptions.sort_by_key(|e| e.original_start);
        let mut pending = None;
        if old.is_meeting && old.meeting_request_sent && event::is_organizer(&old, account) && event::meeting_changed(&before, &edited) {
            let (h, me) = tri!(host(state, account).await);
            let (c, outbox) = tri!(organizer::on_update_occurrence(&me, &old, new, occ.original_start, Send::AllAndSaveCopy).map_err(assist_error));
            new = c;
            pending = Some((h, me, outbox));
        }
        if let Err(e) = state.store.update_props(account.id, l.item.id, &l.item.subject, &new.to_props()).await {
            return mutation_error(e);
        }
        if let Some((h, me, outbox)) = pending
            && let Err(e) = outbox.send(&h, &me, account.id).await
        {
            return assist_error(e);
        }
        let l = tri!(load(state, account, &event::occurrence_id(l.item.id, occ.original_start)).await);
        return ok_json(loaded_json(account, &l, out));
    }
    let mut edited = old.clone();
    tri!(event::apply(&mut edited, &o, &old, false, false, MAX_BODY));
    let mut pending = None;
    let owner_meeting = event::is_organizer(&old, account) && (old.is_meeting || edited.attendees.iter().any(|a| !a.email.eq_ignore_ascii_case(&account.primary_address)));
    if owner_meeting {
        let mode = if event::meeting_changed(&old, &edited) { Send::AllAndSaveCopy } else { Send::None };
        let (h, me) = tri!(host(state, account).await);
        let (c, outbox) = tri!(organizer::on_update(&me, &old, edited, mode).map_err(assist_error));
        edited = c;
        pending = Some((h, me, outbox));
    }
    let mut item = match state.store.update_props(account.id, l.item.id, &edited.subject, &edited.to_props()).await {
        Ok(i) => i,
        Err(e) => return mutation_error(e),
    };
    if edited.categories != old.categories {
        item = match state.store.set_flags(account.id, item.id, item.flags, Some(&keywords_with(&item, &edited.categories))).await {
            Ok(i) => i,
            Err(e) => return mutation_error(e),
        };
    }
    if let Some((h, me, outbox)) = pending
        && let Err(e) = outbox.send(&h, &me, account.id).await
    {
        return assist_error(e);
    }
    ok_json(reread(state, account, item, out).await)
}

/// `DELETE /me/events/{id}`: into Deleted Items; the organizer's sent meeting is cancelled to the attendees. One
/// occurrence is taken out of its series (cancelled to the attendees of the organizer's sent meeting).
pub(crate) async fn delete(state: &AppState, account: &Account, id: &str) -> Response {
    let l = tri!(load(state, account, id).await);
    let sent_meeting = l.cal.is_meeting && l.cal.meeting_request_sent && event::is_organizer(&l.cal, account);
    if let Some(occ) = &l.occ {
        let when = occ.original_start;
        let c = if sent_meeting {
            let (h, me) = tri!(host(state, account).await);
            tri!(organizer::on_delete_occurrence(&h, &me, account.id, &l.cal, when, Send::AllAndSaveCopy).await.map_err(assist_error))
        } else {
            let mut c = l.cal.clone();
            c.exceptions.retain(|e| e.original_start != Some(when));
            if !c.deleted_occurrences.contains(&when) {
                c.deleted_occurrences.push(when);
            }
            c
        };
        return match state.store.update_props(account.id, l.item.id, &l.item.subject, &c.to_props()).await {
            Ok(_) => StatusCode::NO_CONTENT.into_response(),
            Err(e) => mutation_error(e),
        };
    }
    if sent_meeting {
        let (h, me) = tri!(host(state, account).await);
        if let Err(e) = organizer::on_delete(&h, &me, account.id, &l.cal, Send::AllAndSaveCopy).await {
            return assist_error(e);
        }
    }
    match ex_assist::calendar::to_deleted(&state.store, account.id, &l.item).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => mutation_error(e),
    }
}

fn comment_of(o: &Map<String, Value>) -> Result<Option<String>, Response> {
    match o.get("comment") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= MAX_COMMENT => Ok(Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
        Some(_) => Err(bad("ErrorPropertyValidationFailure", "comment must be a string of at most 64 KB.")),
    }
}

/// `POST /me/events/{id}/accept|tentativelyAccept|decline` `{comment, sendResponse, proposedNewTime}`: the attendee
/// answers the meeting (or one occurrence of it).
async fn answer(state: &AppState, account: &Account, id: &str, action: &str, body: Body) -> Response {
    let o = tri!(json_body(body, MAX_COMMENT + 4096).await);
    let l = tri!(load(state, account, id).await);
    let status = match action {
        "accept" => ResponseStatus::Accepted,
        "tentativelyAccept" => ResponseStatus::Tentative,
        _ => ResponseStatus::Declined,
    };
    let send = match o.get("sendResponse") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return bad("ErrorPropertyValidationFailure", "sendResponse must be true or false."),
    };
    let comment = tri!(comment_of(&o));
    let proposed = match o.get("proposedNewTime") {
        None | Some(Value::Null) => None,
        Some(p) if status != ResponseStatus::Accepted => {
            let (Some(s), Some(e)) = (p.get("start"), p.get("end")) else {
                return bad("ErrorInvalidOperation", "The proposed new time is missing its start or end.");
            };
            let (s, _, _) = tri!(event::parse_dtz(s, "proposedNewTime.start"));
            let (e, _, _) = tri!(event::parse_dtz(e, "proposedNewTime.end"));
            if e < s {
                return bad("ErrorCalendarEndDateIsEarlierThanStartDate", "The end date occurs before the start date.");
            }
            Some((s, e))
        }
        Some(_) => return bad("ErrorInvalidOperation", "A new time can be proposed only with tentativelyAccept or decline."),
    };
    if proposed.is_some() && (!send || l.occ.is_some()) {
        return bad("ErrorInvalidOperation", "A new time is proposed with a response that is sent, for the whole meeting.");
    }
    let answer = Answer { comment, proposed, instance: l.occ.as_ref().map(|o| o.original_start), ..Answer::new(status) };
    let disposition = if send { Disposition::SendAndSaveCopy } else { Disposition::None };
    let (h, _) = tri!(host(state, account).await);
    match respond::respond(&h, account.id, account.id, &l.item, &answer, disposition).await {
        Ok(_) => StatusCode::ACCEPTED.into_response(),
        Err(e) => assist_error(e),
    }
}

/// `POST /me/events/{id}/cancel` `{comment}`: the organizer cancels the meeting (the attendees get the cancellation, the
/// item goes to Deleted Items), or one occurrence of it.
async fn cancel(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body, MAX_COMMENT + 4096).await);
    let comment = tri!(comment_of(&o));
    let l = tri!(load(state, account, id).await);
    if !event::is_organizer(&l.cal, account) {
        return bad("ErrorCalendarIsNotOrganizer", "User must be an organizer for CancelCalendarItem action.");
    }
    if !l.cal.is_meeting {
        return bad("ErrorInvalidOperation", "Only a meeting with attendees can be cancelled; delete the event instead.");
    }
    let (h, me) = tri!(host(state, account).await);
    if let Some(occ) = &l.occ {
        let c = tri!(organizer::on_delete_occurrence(&h, &me, account.id, &l.cal, occ.original_start, Send::AllAndSaveCopy).await.map_err(assist_error));
        return match state.store.update_props(account.id, l.item.id, &l.item.subject, &c.to_props()).await {
            Ok(_) => StatusCode::ACCEPTED.into_response(),
            Err(e) => mutation_error(e),
        };
    }
    match organizer::cancel_item(&h, &me, account.id, &l.item, &l.cal, Disposition::SendAndSaveCopy, comment.map(|c| (c, false))).await {
        Ok(_) => StatusCode::ACCEPTED.into_response(),
        Err(e) => assist_error(e),
    }
}
