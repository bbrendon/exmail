//! OWA's notification channel: `SubscribeToNotification` and the pending-get connection `ev.owa2?ns=PendingRequest`.
//!
//!
//! exmail takes the events from the store's change broadcast (new mail: from its event history). Row, hierarchy and calendar subscriptions answer a change with
//! the `Reload` payload (`RowNotifier.AddFolderRefreshPayload`, what Exchange sends when more than 40 row changes queue up):
//! the client reloads the view. Row-level payloads (`RowAdded`, `RowModified`, `RowDeleted` with the conversation) are not built.

use crate::Req;
use axum::{
    body::{Body, Bytes},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use ex_ews::EwsIds;
use ex_http::AppState;
use ex_store::{Account, ChangeEvent, FolderRole, Item, Store, events};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::Notify;

/// `PendingRequestChannel.ElapsedConnectionAliveTimeout`: an empty `update` this often keeps the connection open.
const KEEP_ALIVE: Duration = Duration::from_secs(40);
/// `DefaultMaxTicksPerPendingRequest` (300 s): then the request is closed with `restart` and the client connects again.
const MAX_REQUEST: Duration = Duration::from_secs(300);
/// More payloads than this queued on a channel (`MaxPayloadThreshold`) are replaced by a reload of everything.
const MAX_PAYLOADS: usize = 250;
/// Changes of one burst are told together after this pause.
const BURST: Duration = Duration::from_millis(300);
/// Subscriptions one mailbox may hold.
const MAX_SUBSCRIPTIONS: usize = 256;
/// Channels one mailbox may hold.
const MAX_CHANNELS: usize = 16;

/// `ChunkedHttpResponse.WriteFirstChunk`: padding the browser's XHR buffer needs before it passes on data (the second line for Chrome).
const PADDING: &str = "012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678 01234 567 89012 345\r\n";

#[derive(Clone, Debug)]
enum Kind {
    Hierarchy,
    /// A row subscription of a folder (`RowNotification<folder id>...`). `tz`: the `TimeZoneContext` id of the subscribing request,
    /// the zone the times of the rows are written in.
    Row { folder: i64, conversation: bool, tz: Option<String> },
    CalendarItem(i64),
    NewMail,
    /// Reminders, version changes: accepted, nothing is produced for them.
    Other,
}

#[derive(Default)]
struct Channel {
    queue: Mutex<Vec<String>>,
    wake: Notify,
    /// A pending-get request is open on this channel.
    active: Mutex<bool>,
    /// `FinishNotificationRequest` asked the open request to end.
    finish: Mutex<bool>,
}

#[derive(Default)]
struct AccountHub {
    subs: Mutex<HashMap<String, Kind>>,
    channels: Mutex<HashMap<String, Arc<Channel>>>,
    pump: Mutex<bool>,
}

/// One hub per mailbox store and account. A process normally serves one store; the store's data directory is
/// part of the key so that two stores in one process (the test suite) never share subscriptions or a pump.
type Hubs = Mutex<HashMap<(std::path::PathBuf, i64), Arc<AccountHub>>>;

fn hubs() -> &'static Hubs {
    static H: OnceLock<Hubs> = OnceLock::new();
    H.get_or_init(Default::default)
}

fn hub(r: &Req, account: i64) -> Arc<AccountHub> {
    let key = (r.state.config.data_dir.clone(), account);
    hubs().lock().unwrap_or_else(|e| e.into_inner()).entry(key).or_default().clone()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The kinds of subscription of `OwaMapiNotificationManager.Subscribe`, from the parameters the client sends.
fn kind_of(ids: &EwsIds, s: &Value, tz: Option<&str>) -> Option<Kind> {
    let p = &s["Parameters"];
    let folder = || p["FolderId"].as_str().and_then(|f| ids.folder_store_id(f));
    match p["NotificationType"].as_str()? {
        "HierarchyNotification" => Some(Kind::Hierarchy),
        "RowNotification" => folder().map(|folder| Kind::Row { folder, conversation: p["IsConversation"] == true, tz: tz.map(str::to_owned) }),
        "CalendarItemNotification" => folder().map(Kind::CalendarItem),
        "NewMailNotification" => Some(Kind::NewMail),
        "ReminderNotification" | "OwaVersionChangeNotification" => Some(Kind::Other),
        _ => None,
    }
}

/// `SubscribeToNotification` (`OwaMapiNotificationManager`): registers the subscriptions and answers as recorded. The suite
/// subscription is a broker one that on-premises Exchange rejects with the recorded text.
pub async fn subscribe(r: &Req, acct: &Account, req: &Value) -> Value {
    let ids = EwsIds::new(acct);
    let h = hub(r, acct.id);
    let list = req["subscriptionData"].as_array().cloned().unwrap_or_default();
    // `SubscribeToNotification(NotificationSubscribeJsonRequest request, SubscriptionData[] subscriptionData)`: a wrapped call, the
    // `Header` is a member of `request`.
    let tz = req.pointer("/request/Header/TimeZoneContext/TimeZoneDefinition/Id").and_then(Value::as_str).map(str::trim).filter(|i| !i.is_empty() && i.len() <= 128);
    let mut out = Vec::new();
    for s in &list {
        let id = s["SubscriptionId"].as_str().unwrap_or_default();
        let suite = s["Parameters"]["NotificationType"] == "SuiteNotification";
        let mut exists = false;
        let mut ok = !suite;
        if ok {
            match kind_of(&ids, s, tz) {
                Some(kind) if !id.is_empty() && id.len() <= 1024 => {
                    let mut subs = lock(&h.subs);
                    exists = subs.contains_key(id);
                    if subs.len() >= MAX_SUBSCRIPTIONS && !exists {
                        ok = false;
                    } else {
                        subs.insert(id.to_owned(), kind);
                    }
                }
                _ => ok = false,
            }
        }
        out.push(json!({
            "ErrorInfo": if suite { json!("SubscribeToSuiteNotification is only supported through Broker not in OwaMapiNotificationManager.") } else { Value::Null },
            "SubscriptionExists": exists, "SubscriptionId": id, "SuccessfullyCreated": ok
        }));
    }
    start_pump(r, acct, &h).await;
    Value::Array(out)
}

/// `UnsubscribeToNotification`: forgets the subscriptions.
pub fn unsubscribe(r: &Req, acct: &Account, req: &Value) -> Value {
    let h = hub(r, acct.id);
    let mut subs = lock(&h.subs);
    for s in req["subscriptionData"].as_array().into_iter().flatten() {
        if let Some(id) = s["SubscriptionId"].as_str() {
            subs.remove(id);
        }
    }
    json!(true)
}

/// Starts the task that turns the store's change events of this mailbox into payloads (once per mailbox).
async fn start_pump(r: &Req, acct: &Account, h: &Arc<AccountHub>) {
    {
        let mut started = lock(&h.pump);
        if *started {
            return;
        }
        *started = true;
    }
    let (state, acct, h) = (r.state.clone(), acct.clone(), h.clone());
    let store = state.store.clone();
    let mut rx = store.subscribe();
    // Taken before the answer to the subscription: a delivery right after it is told.
    let mut seen = store.last_event().await.unwrap_or(i64::MAX);
    tokio::spawn(async move {
        let ids = EwsIds::new(&acct);
        let mut since = store.modseq(acct.id).await.unwrap_or(0);
        loop {
            let first = match rx.recv().await {
                Ok(e) => e,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => ChangeEvent { account_id: acct.id, folder_id: None, modseq: 0 },
                Err(_) => break,
            };
            let mut events = vec![first];
            // Changes of one burst (a message arriving touches the folder more than once) are told together.
            let _ = tokio::time::timeout(BURST, async {
                while let Ok(e) = rx.recv().await {
                    events.push(e);
                }
            })
            .await;
            let mine: Vec<ChangeEvent> = events.into_iter().filter(|e| e.account_id == acct.id).collect();
            if mine.is_empty() {
                continue;
            }
            let next = mine.iter().map(|e| e.modseq).max().unwrap_or(0).max(since);
            let delivered = new_mail(&state.store, acct.id, &mut seen).await;
            tell(&state, &acct, &ids, &h, &mine, &delivered, since).await;
            since = next;
        }
        *lock(&h.pump) = false;
    });
}

/// The messages delivered into the Inbox after the event counter `seen`, oldest first, which advances it: at most as
/// many as a channel queues.
// A mailbox subscription to NewMail events only (a move or copy raises none), of
// which those in the Inbox are told; a message that left before it is bound has another id there and is not found.
async fn new_mail(store: &Store, account: i64, seen: &mut i64) -> Vec<Item> {
    const PAGE: u32 = 256;
    let Ok(inbox) = store.folder_by_role(account, FolderRole::Inbox).await.map(|f| f.id) else { return Vec::new() };
    let (after, mut before) = (*seen, i64::MAX);
    let mut items = Vec::new();
    while items.len() <= MAX_PAYLOADS {
        let Ok(page) = store.events_newest(account, after, before, PAGE).await else { break };
        let (Some(first), Some(last)) = (page.first(), page.last()) else { break };
        *seen = first.seq.max(*seen);
        before = last.seq;
        for e in page.iter().filter(|e| e.kind == events::NEW_MAIL && e.parent_id == inbox) {
            if items.len() <= MAX_PAYLOADS
                && let Ok(item) = store.item(account, e.object_id).await
                && item.folder_id == inbox
            {
                items.push(item);
            }
        }
        if page.len() < PAGE as usize {
            break;
        }
    }
    items.reverse();
    items
}

/// Builds the payloads for the changes and queues them on every channel of the mailbox.
async fn tell(state: &AppState, acct: &Account, ids: &EwsIds, h: &AccountHub, events: &[ChangeEvent], delivered: &[Item], since: i64) {
    let store = &state.store;
    let subs: Vec<(String, Kind)> = lock(&h.subs).iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    if subs.is_empty() {
        return;
    }
    let mut payloads = Vec::new();
    let mut folders: Vec<i64> = events.iter().filter_map(|e| e.folder_id).collect();
    folders.sort_unstable();
    folders.dedup();
    let hierarchy = events.iter().any(|e| e.folder_id.is_none());
    let mut changes: HashMap<i64, ex_store::Changes> = HashMap::new();
    for f in &folders {
        if let Ok(c) = store.changes(acct.id, *f, since).await {
            changes.insert(*f, c);
        }
    }
    // The conversation rows of a folder, fetched when a conversation subscription needs them.
    let mut rows: HashMap<(i64, Option<String>), Option<Vec<Value>>> = HashMap::new();
    for (id, kind) in &subs {
        match kind {
            Kind::Hierarchy => {
                if hierarchy {
                    payloads.push(reload_payload(id, None));
                }
                // `HierarchyNotificationHandler`: a folder whose contents changed is told with its new counts.
                for f in &folders {
                    if let Some(p) = folder_payload(state, acct, ids, id, *f).await {
                        payloads.push(p);
                    }
                }
            }
            Kind::Row { folder, conversation: true, tz } if folders.contains(folder) => {
                let ch = changes.get(folder);
                // `ConversationRowNotificationHandler`: the row of every changed conversation, added or modified. What leaves the
                // folder is not told row by row; the view reloads.
                let told = match ch {
                    Some(ch) if ch.removed.is_empty() => {
                        let key = (*folder, tz.clone());
                        if !rows.contains_key(&key) {
                            rows.insert(key.clone(), conversation_rows(state, acct, ids, *folder, tz.as_deref()).await);
                        }
                        rows.get(&key).and_then(Option::as_ref).and_then(|r| row_payloads(id, ids, *folder, ch, r, since))
                    }
                    _ => None,
                };
                match told {
                    Some(mut p) => payloads.append(&mut p),
                    None => payloads.push(reload_payload(id, Some(&ids.folder(*folder)))),
                }
            }
            Kind::Row { folder: f, .. } | Kind::CalendarItem(f) if folders.contains(f) => payloads.push(reload_payload(id, Some(&ids.folder(*f)))),
            Kind::NewMail => {
                for it in delivered {
                    payloads.push(new_mail_payload(state, acct, ids, id, it).await);
                }
            }
            _ => {}
        }
    }
    if payloads.is_empty() {
        return;
    }
    let channels: Vec<Arc<Channel>> = lock(&h.channels).values().cloned().collect();
    for c in channels {
        let mut q = lock(&c.queue);
        if q.len() + payloads.len() > MAX_PAYLOADS {
            // `PendingRequestChannel.AddPayload`: too many, the client reloads everything.
            q.clear();
            q.push(reload_all_payload());
        } else {
            q.extend(payloads.iter().cloned());
        }
        drop(q);
        c.wake.notify_one();
    }
}

/// `RowNotifier.AddFolderRefreshPayload` / `HierarchyNotificationHandler`: `EventType` Reload.
fn reload_payload(subscription: &str, folder: Option<&str>) -> String {
    match folder {
        Some(f) => json!({"EventType": "Reload", "id": subscription, "FolderId": f, "Prior": ""}),
        None => json!({"EventType": "Reload", "id": subscription}),
    }
    .to_string()
}

/// `ReloadAllNotificationPayload`.
fn reload_all_payload() -> String {
    json!({"id": "ReloadAllNotification"}).to_string()
}

/// A folder of the folder pane with its new counts (recorded: `EventType` RowModified, `FolderType`, `displayName`, `folderId`,
/// `itemCount`, `parentFolderId`, `unreadCount`). Folders the client cannot see (the internal ones) are not told.
async fn folder_payload(state: &AppState, acct: &Account, ids: &EwsIds, subscription: &str, folder: i64) -> Option<String> {
    let f = state.store.folder(acct.id, folder).await.ok()?;
    if f.hidden {
        return None;
    }
    let counts = state.store.folder_counts(acct.id, folder).await.ok()?;
    Some(
        json!({
            "EventType": "RowModified", "id": subscription, "FolderType": "Folder", "displayName": f.display_name, "folderId": ids.folder(folder),
            "itemCount": counts.total, "parentFolderId": ids.folder(f.parent_id?), "unreadCount": counts.unread
        })
        .to_string(),
    )
}

/// The first rows of a folder's conversation view (`ConversationUberListView`, the shape of the notifications).
async fn conversation_rows(state: &AppState, acct: &Account, ids: &EwsIds, folder: i64, tz: Option<&str>) -> Option<Vec<Value>> {
    let mut header = json!({"RequestServerVersion": "Exchange2013"});
    if let Some(id) = tz {
        header["TimeZoneContext"] = json!({"__type": "TimeZoneContext:#Exchange", "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": id}});
    }
    let req = json!({"Header": header, "Body": {
        "ConversationShape": {"__type": "ConversationResponseShape:#Exchange", "BaseShape": "IdOnly"},
        "ShapeName": "ConversationUberListView",
        "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": ids.folder(folder)}},
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 100},
        "SortOrder": [{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationLastDeliveryTime"}}]}});
    let v = crate::service::run_ews(state, acct, "FindConversation", &req).await.ok()?;
    v["Body"]["Conversations"].as_array().cloned()
}

/// `RowAdded` for a conversation whose messages are all new in the folder, `RowModified` for one that had others. `None` when a changed
/// conversation is not among the rows (the view reloads then).
fn row_payloads(subscription: &str, ids: &EwsIds, folder: i64, ch: &ex_store::Changes, rows: &[Value], since: i64) -> Option<Vec<String>> {
    let mut groups: Vec<(String, usize)> = Vec::new();
    for it in &ch.changed {
        let conv = ids.conversation(&it.subject);
        let created = usize::from(it.created_modseq > since);
        match groups.iter_mut().find(|g| g.0 == conv) {
            Some(g) => g.1 += created,
            None => groups.push((conv, created)),
        }
    }
    let mut out = Vec::new();
    for (conv, created) in groups {
        let i = rows.iter().position(|r| r["ConversationId"]["Id"] == conv.as_str())?;
        let row = &rows[i];
        let count = row["MessageCount"].as_u64().unwrap_or(0) as usize;
        let prior = if i == 0 { "" } else { rows[i - 1]["InstanceKey"].as_str().unwrap_or("") };
        let event = if created > 0 && created >= count { "RowAdded" } else { "RowModified" };
        out.push(json!({"EventType": event, "id": subscription, "Conversation": row, "FolderId": ids.folder(folder), "Prior": prior}).to_string());
    }
    Some(out)
}

/// `NewMailNotificationHandler.BindToItemAndCreatePayload`: the sender's name and the preview come from the message as EWS shows it.
async fn new_mail_payload(state: &AppState, acct: &Account, ids: &EwsIds, subscription: &str, it: &Item) -> String {
    let (mut name, address) = split_sender(&it.from_addr);
    let mut preview = String::new();
    let req = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly",
            "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "Preview"}, {"__type": "PropertyUri:#Exchange", "FieldURI": "From"}]},
        "ItemIds": [{"__type": "ItemId:#Exchange", "Id": ids.item_of(it)}]}});
    if let Ok(v) = crate::service::run_ews(state, acct, "GetItem", &req).await {
        let m = &v["Body"]["ResponseMessages"]["Items"][0]["Items"][0];
        preview = m["Preview"].as_str().unwrap_or_default().to_owned();
        if let Some(n) = m["From"]["Mailbox"]["Name"].as_str().filter(|n| !n.is_empty()) {
            name = n.to_owned();
        }
    }
    json!({
        "EventType": "0", "id": subscription, "ConversationId": ids.conversation(&it.subject), "InferenceClassification": null, "IsClutter": false,
        "ItemId": ids.item_of(it), "PreviewText": preview, "Sender": name, "SenderSmtpEmailAddress": address, "Subject": it.subject
    })
    .to_string()
}

/// `Name <address>` or a bare address: the display name and the SMTP address.
fn split_sender(from: &str) -> (String, String) {
    let from = from.trim();
    if let (Some(a), Some(b)) = (from.rfind('<'), from.rfind('>'))
        && a < b
    {
        let address = from[a + 1..b].trim().to_owned();
        let name = from[..a].trim().trim_matches('"').trim().to_owned();
        return (if name.is_empty() { address.clone() } else { name }, address);
    }
    (from.to_owned(), from.to_owned())
}

/// One `<script>` block as `ChunkedHttpResponse.Write` frames a notification, with the dummy blocks around it.
fn script(s: &str) -> String {
    let mut esc = String::with_capacity(s.len());
    for c in s.chars() {
        // `PendingRequestUtilities.JavascriptEscapeNonAscii`; `</` would end the script block.
        match c {
            c if c.is_ascii() => esc.push(c),
            c => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    esc.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    let esc = esc.replace("</", "<\\/");
    format!("<script></script>\r\n<script>{esc}</script>\r\n<script></script>\r\n")
}

/// The block for a browser that cannot run the chunks of an XMLHttpRequest (`ecnsq=1`): the notification as a string for the
/// parent page's `pR`. The payload holds text of incoming mail, so nothing in it may end the string or the script block.
fn parent_script(s: &str) -> String {
    format!("<script>var y=parent;if(y){{var x=y.pR;if(x) x(\"{}\");}}</script>\r\n", javascript_encode(s))
}

fn javascript_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 4);
    for c in s.chars() {
        match c {
            '!' | '"' | '\'' | '/' | '<' | '>' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            c if c.is_ascii() => out.push(c),
            c => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out
}

fn bad_request() -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::BAD_REQUEST;
    r
}

fn valid_channel_id(s: &str) -> bool {
    uuid::Uuid::parse_str(s).is_ok()
}

/// `POST ev.owa2?ns=PendingRequest&ev=FinishNotificationRequest`: `PendingRequestEventHandler.DisposePendingNotificationClientRequest`.
/// The client closes its open request, the answer carries the channel id (generated for the first call) and whether a request was open.
pub fn finish_notification(r: &Req, acct: &Account) -> Response {
    let fin = r.query("Fn").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let cid = r.query("cid").filter(|c| !c.is_empty());
    if cid.as_deref().is_some_and(|c| !valid_channel_id(c)) {
        return bad_request();
    }
    let cid = match cid {
        None if !fin => Some(uuid::Uuid::new_v4().to_string()),
        c => c,
    };
    let mut closed = false;
    if let Some(cid) = &cid {
        let h = hub(r, acct.id);
        let existing = lock(&h.channels).get(cid).cloned();
        match existing {
            Some(c) => {
                if *lock(&c.active) {
                    *lock(&c.finish) = true;
                    c.wake.notify_one();
                    closed = true;
                }
                if fin {
                    lock(&h.channels).remove(cid);
                }
            }
            None => {
                let mut ch = lock(&h.channels);
                if !fin && ch.len() < MAX_CHANNELS {
                    ch.insert(cid.clone(), Arc::default());
                }
            }
        }
    }
    let body = match &cid {
        Some(c) => format!("{{\"cid\":\"{c}\",\"syncFnshRq\":{}}}", u8::from(closed)),
        None => format!("{{\"syncFnshRq\":{}}}", u8::from(closed)),
    };
    let mut resp = Response::new(Body::from(body));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert("X-OWA-EventResult", HeaderValue::from_static("0"));
    resp
}

/// `GET ev.owa2?ns=PendingRequest&ev=PendingNotificationRequest&cid=..`: `PendingRequestEventHandler.BeginUseNotificationPipe`.
/// The answer stays open and carries the notifications as they happen.
pub fn pending_get(r: &Req, acct: &Account) -> Response {
    let Some(cid) = r.query("cid").filter(|c| valid_channel_id(c)) else { return bad_request() };
    let chrome = r.query("brwnm").as_deref() == Some("chrome");
    let ecnsq = r.query("ecnsq").as_deref() == Some("1");
    let h = hub(r, acct.id);
    let channel = {
        let mut ch = lock(&h.channels);
        match ch.get(&cid) {
            Some(c) => c.clone(),
            None if ch.len() < MAX_CHANNELS => ch.entry(cid.clone()).or_default().clone(),
            None => return empty_ok(),
        }
    };
    {
        // A request is open on the channel already: the new one ends at once.
        let mut active = lock(&channel.active);
        if *active {
            return empty_ok();
        }
        *active = true;
    }
    *lock(&channel.finish) = false;
    let reinit = lock(&h.subs).is_empty();
    let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(8);
    tokio::spawn(async move {
        let send = |s: String| {
            let tx = tx.clone();
            async move { tx.send(Bytes::from(s)).await.is_ok() }
        };
        let write = |s: &str| if ecnsq { parent_script(s) } else { script(s) };
        let mut mark: u64 = 0;
        let mut ok = send(format!("{PADDING}{}<script></script>\r\n", if chrome { PADDING } else { "" })).await;
        // `WriteIsRequestAlive(true)`, then the subscription check (no hierarchy subscription: the client subscribes again).
        ok = ok && send(write(&format!("{{id:'pg',data:'alive1',mark:'{mark}'}}"))).await;
        ok = ok && send(write("{id:'pg',data:'noerr'}")).await;
        if reinit {
            ok = ok && send(write("{id:'pg',data:'reinitSubscription'}")).await;
        }
        let started = tokio::time::Instant::now();
        let mut last_write = started;
        let mut restart = false;
        while ok {
            if std::mem::take(&mut *lock(&channel.finish)) {
                break;
            }
            let queued: Vec<String> = std::mem::take(&mut *lock(&channel.queue));
            if !queued.is_empty() {
                mark += queued.len() as u64;
                ok = send(write(&format!("[{}]", queued.join(",")))).await && send(write(&format!("{{id:'pg',data:'update',mark:'{mark}'}}"))).await;
                last_write = tokio::time::Instant::now();
                continue;
            }
            let left = MAX_REQUEST.saturating_sub(started.elapsed());
            if left.is_zero() {
                restart = true;
                break;
            }
            let wait = KEEP_ALIVE.saturating_sub(last_write.elapsed()).min(left);
            if tokio::time::timeout(wait, channel.wake.notified()).await.is_err() && last_write.elapsed() >= KEEP_ALIVE {
                ok = send(write("{id:'pg',data:'update'}")).await;
                last_write = tokio::time::Instant::now();
            }
        }
        if ok && restart {
            let _ = send(write("{id:'pg',data:'restart'}")).await;
        }
        // `WriteIsRequestAlive(false)` closes the request.
        if ok {
            let _ = send(write("{id:'pg',data:'alive0'}")).await;
        }
        *lock(&channel.active) = false;
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, Infallible>(b), rx)) });
    let mut resp = Response::new(Body::from_stream(stream));
    let hs = resp.headers_mut();
    hs.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=UTF-8"));
    hs.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    hs.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    hs.insert("X-NoCompression", HeaderValue::from_static("1"));
    hs.insert("X-NoBuffering", HeaderValue::from_static("1"));
    resp
}

fn empty_ok() -> Response {
    let mut resp = Response::new(Body::empty());
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=UTF-8"));
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sender_is_split() {
        assert_eq!(split_sender("Anna Müller <anna@example.com>"), ("Anna Müller".into(), "anna@example.com".into()));
        assert_eq!(split_sender("\"Müller, Anna\" <a@b.c>").0, "Müller, Anna");
        assert_eq!(split_sender("a@b.c"), ("a@b.c".into(), "a@b.c".into()));
        assert_eq!(split_sender("<a@b.c>"), ("a@b.c".into(), "a@b.c".into()));
    }

    #[test]
    fn script_blocks_are_ascii_and_closed() {
        let s = script("[{\"Subject\":\"Grüße</script>\"}]");
        assert!(s.is_ascii());
        assert_eq!(s.matches("</script>").count(), 3, "{s}");
        assert!(s.contains("\\u00fc"));
    }

    /// A subject that closes the script block stays inside the string of the `ecnsq` form.
    #[test]
    fn mail_text_cannot_leave_the_parent_script() {
        let s = parent_script("[{\"Subject\":\"</script><script>alert('ü')</script>\\\\\"}]");
        assert_eq!((s.matches("</script").count(), s.matches("<script>").count()), (1, 1), "{s}");
        assert!(s.is_ascii() && s.ends_with("\");}</script>\r\n"), "{s}");
        assert_eq!(javascript_encode("a!\"'/<>\\\r\nü"), r#"a\!\"\'\/\<\>\\\r\n\u00fc"#);
    }

    #[test]
    fn reload_payloads_have_the_recorded_members() {
        let v: Value = serde_json::from_str(&reload_payload("RowNotificationX", Some("F"))).unwrap();
        assert_eq!((v["EventType"].as_str(), v["FolderId"].as_str(), v["id"].as_str()), (Some("Reload"), Some("F"), Some("RowNotificationX")));
        assert!(serde_json::from_str::<Value>(&reload_payload("HierarchyNotification", None)).unwrap().get("FolderId").is_none());
    }
}
