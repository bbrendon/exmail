//! Pull and streaming notifications, read from the store's event history (`ex_store::events`) and woken by
//! `store.subscribe()`.
//!
//! The watermark is an event counter of the database. The subscription registry only holds which folders and event
//! types a subscription covers, and its owner.

use super::{close, message, open, require, typed_children};
use crate::{
    Ctx, Ver, envelope,
    error::{EwsError, R},
    ids::{self, IdCtx},
    render::resolve_folder,
    xml::{NS_M, NS_T, Node, Out},
};
use axum::{body::Body, http::header, response::Response};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use bytes::Bytes;
use chrono::DateTime;
use ex_store::{Store, events as history};
use uuid::Uuid;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Mutex, OnceLock, atomic::{AtomicU64, Ordering}},
    time::{Duration, Instant},
};

const MAX_SUBSCRIPTIONS: usize = 20;
const MAX_EVENTS: usize = 50;
/// Events one read of the history takes, and how many reads one question may make to find those of a subscription.
const SCAN_BATCH: u32 = 500;
const SCAN_BATCHES: usize = 20;
/// The events of one streamed message.
const MAX_STREAM_EVENTS: usize = 100;
/// More events than this waiting are missed events.
const QUEUE_SIZE: usize = 500;
/// The text of a watermark whose events are no longer kept (lab).
const EVENT_NOT_FOUND: &str = "The watermark used for creating this subscription was not found., An exception occurred while reading the MDB event history.";
/// Streaming heartbeat (`StreamingConnection.DefaultPeriodicConnectionCheckInterval`).
pub static HEARTBEAT_MS: AtomicU64 = AtomicU64::new(45_000);

#[derive(Clone)]
struct Sub {
    /// The authenticated user that owns the subscription.
    owner: i64,
    /// The mailbox it watches (the owner's own, or one the owner has rights to).
    account_id: i64,
    ids: IdCtx,
    folders: Vec<i64>,
    all: bool,
    types: HashSet<String>,
    timeout: Duration,
    last_access: Instant,
    streaming: bool,
    /// Streaming: the event counter up to which the history has been read, by whichever connection.
    mark: i64,
    /// Streaming: the connection that serves the subscription; it does not expire meanwhile.
    connection: Option<u64>,
}

fn registry() -> &'static Mutex<HashMap<String, Sub>> {
    static R: OnceLock<Mutex<HashMap<String, Sub>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

fn encode_mark(guid: &Uuid, counter: i64) -> String {
    let mut b = 1i32.to_le_bytes().to_vec();
    b.extend_from_slice(&guid.to_bytes_le());
    b.extend_from_slice(&counter.to_le_bytes());
    b.push(0);
    B64.encode(b)
}

/// The event counter of a watermark of this database.
fn decode_mark(s: &str, guid: &Uuid) -> R<i64> {
    let bad = || EwsError::new("ErrorInvalidWatermark");
    let b = B64.decode(s.trim()).map_err(|_| bad())?;
    if b.len() != 29 || b[..4] != 1i32.to_le_bytes() || b[4..20] != guid.to_bytes_le() {
        return Err(bad());
    }
    let counter = i64::from_le_bytes(b[20..28].try_into().unwrap_or([0; 8]));
    if counter < 0 { Err(bad()) } else { Ok(counter) }
}

fn new_sub_id(ctx_guid: &uuid::Uuid) -> String {
    let mut b = uuid::Uuid::new_v4().as_bytes().to_vec();
    b.extend_from_slice(ctx_guid.as_bytes());
    B64.encode(b)
}

fn locked() -> std::sync::MutexGuard<'static, HashMap<String, Sub>> {
    registry().lock().unwrap_or_else(|e| e.into_inner())
}

fn expire(g: &mut HashMap<String, Sub>) {
    let now = Instant::now();
    g.retain(|_, s| s.connection.is_some() || now.duration_since(s.last_access) < s.timeout);
}

/// Wakes the streaming connections when a subscription is taken over or removed.
fn changed() -> &'static tokio::sync::watch::Sender<u64> {
    static C: OnceLock<tokio::sync::watch::Sender<u64>> = OnceLock::new();
    C.get_or_init(|| tokio::sync::watch::channel(0).0)
}

fn remove(id: &str) {
    locked().remove(id);
    changed().send_modify(|n| *n += 1);
}

fn lookup(id: &str, owner: i64, refresh: bool) -> R<Sub> {
    let mut g = locked();
    let now = Instant::now();
    expire(&mut g);
    match g.get_mut(id) {
        Some(s) if s.owner == owner => {
            if refresh {
                s.last_access = now;
            }
            Ok(s.clone())
        }
        Some(_) => Err(EwsError::new("ErrorInvalidSubscription")),
        None => Err(EwsError::new("ErrorSubscriptionNotFound")),
    }
}

pub async fn subscribe(ctx: &Ctx, req: &Node) -> R<String> {
    let (req_el, streaming) = if let Some(p) = req.m("PullSubscriptionRequest") {
        (p, false)
    } else if let Some(s) = req.m("StreamingSubscriptionRequest") {
        (s, true)
    } else if req.m("PushSubscriptionRequest").is_some() {
        // TODO(live): push subscriptions (POST SendNotification to the client URL).
        return Err(EwsError::msg("ErrorInvalidSubscriptionRequest", "Push subscriptions are not supported."));
    } else {
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: no subscription request."));
    };
    let mut o = Out::new();
    open(&mut o, "Subscribe");
    let r: R<String> = async {
        let all = req_el.attr_bool("SubscribeToAllFolders").unwrap_or(false);
        let folder_nodes = typed_children(req_el.t("FolderIds"));
        if all && !folder_nodes.is_empty() {
            return Err(EwsError::msg("ErrorInvalidSubscriptionRequest", "Subscribing to all folders cannot be combined with folder ids."));
        }
        if !all && folder_nodes.is_empty() {
            return Err(EwsError::msg("ErrorInvalidSubscriptionRequest", "No folder ids were supplied."));
        }
        let mut folders = Vec::new();
        // All folders of one subscription are in one mailbox.
        let mut target = ctx.own();
        for (i, n) in folder_nodes.into_iter().enumerate() {
            let (c, f) = resolve_folder(ctx, n, crate::access::need::VISIBLE).await?;
            if i == 0 {
                target = c;
            } else if c.aid() != target.aid() {
                return Err(EwsError::msg("ErrorInvalidSubscriptionRequest", "Folders of different mailboxes cannot share a subscription."));
            }
            folders.push(f.id);
        }
        let ctx = &target;
        let types: HashSet<String> = req_el.t("EventTypes").map(|e| e.all(NS_T, "EventType").map(|t| t.trimmed().to_owned()).collect()).unwrap_or_default();
        if types.is_empty() {
            // Lab: a subscription without EventTypes is an internal server error fault.
            return Err(EwsError::new("ErrorInternalServerError"));
        }
        let minutes = if streaming {
            30
        } else {
            req_el.t_text("Timeout").and_then(|t| t.parse::<u64>().ok()).map(|t| t.clamp(1, 1440)).ok_or_else(|| EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: Timeout must be between 1 and 1440."))?
        };
        let guid = ctx.store().event_guid().await?;
        let mark = match req_el.t_text("Watermark") {
            Some(w) if !w.is_empty() => {
                let mark = decode_mark(w, &guid)?;
                // Lab: a watermark whose events are no longer kept.
                if !ctx.store().events_kept_since(mark).await? {
                    return Err(EwsError::msg("ErrorEventNotFound", EVENT_NOT_FOUND));
                }
                mark
            }
            _ => ctx.store().last_event().await?,
        };
        let id = new_sub_id(&ctx.ids.guid);
        {
            let mut g = locked();
            let now = Instant::now();
            expire(&mut g);
            if g.values().filter(|s| s.owner == ctx.caller.id).count() >= MAX_SUBSCRIPTIONS {
                return Err(EwsError::new("ErrorExceededSubscriptionCount"));
            }
            g.insert(id.clone(), Sub { owner: ctx.caller.id, account_id: ctx.aid(), ids: ctx.ids.clone(), folders, all, types, timeout: Duration::from_secs(minutes * 60), last_access: now, streaming, mark, connection: None });
        }
        let mut x = Out::new();
        x.el("m:SubscriptionId", &id);
        if !streaming {
            x.el("m:Watermark", &encode_mark(&guid, mark));
        }
        Ok(x.finish())
    }
    .await;
    // Lab: the internal error of a subscription without EventTypes is a SOAP fault (HTTP 500), not a response message.
    if matches!(&r, Err(e) if e.code == "ErrorInternalServerError") {
        return r;
    }
    message(&mut o, "SubscribeResponseMessage", r);
    close(&mut o, "Subscribe");
    Ok(o.finish())
}

pub async fn unsubscribe(ctx: &Ctx, req: &Node) -> R<String> {
    let id = require(req.m("SubscriptionId"), "SubscriptionId")?.trimmed().to_owned();
    let mut o = Out::new();
    open(&mut o, "Unsubscribe");
    let r = lookup(&id, ctx.caller.id, false).map(|_| {
        remove(&id);
        String::new()
    });
    message(&mut o, "UnsubscribeResponseMessage", r);
    close(&mut o, "Unsubscribe");
    Ok(o.finish())
}

/// The kind of an event as EWS names it.
fn event_name(kind: i64) -> Option<&'static str> {
    Some(match kind {
        history::NEW_MAIL => "NewMailEvent",
        history::CREATED => "CreatedEvent",
        history::DELETED => "DeletedEvent",
        history::MODIFIED => "ModifiedEvent",
        history::MOVED => "MovedEvent",
        history::COPIED => "CopiedEvent",
        _ => return None,
    })
}

/// The type subscribed; for all folders the IPM subtree, else the parent is a
/// subscribed folder, or the old parent of a move, or the object is the folder itself.
fn relevant(sub: &Sub, e: &history::Event) -> bool {
    if !event_name(e.kind).is_some_and(|n| sub.types.contains(n)) {
        return false;
    }
    if sub.all {
        return e.ipm;
    }
    sub.folders.iter().any(|f| *f == e.parent_id || (e.kind == history::MOVED && Some(*f) == e.old_parent_id) || (e.is_folder && *f == e.object_id))
}

/// Of the modifications of one object in one folder, the last stays.
fn merge_modified(events: &mut Vec<history::Event>) {
    let mut seen = HashSet::new();
    events.reverse();
    events.retain(|e| e.kind != history::MODIFIED || seen.insert((e.is_folder, e.object_id, e.created_modseq, e.parent_id)));
    events.reverse();
}

/// What one question of a subscription finds.
struct Batch {
    events: Vec<history::Event>,
    more: bool,
    /// The counter the history has been read up to.
    reached: i64,
}

/// The subscription's events after the counter `mark`, at most `limit` of them.
///
/// Only its own events count towards the limit (Exchange queues no others), and the counter passes the others.
async fn collect(store: &Store, sub: &Sub, mark: i64, limit: usize) -> R<Batch> {
    // Read before the events: everything up to it is then among them.
    let last = store.last_event().await?;
    let mut found = Vec::new();
    let mut at = mark;
    let mut more = true;
    'scan: for _ in 0..SCAN_BATCHES {
        let rows = store.events_after(sub.account_id, at, SCAN_BATCH).await?;
        let end = rows.len() < SCAN_BATCH as usize;
        for row in rows {
            let seq = row.seq;
            if relevant(sub, &row) {
                if found.len() == limit {
                    break 'scan;
                }
                found.push(row);
            }
            at = seq;
        }
        if end {
            at = at.max(last);
            more = false;
            break;
        }
    }
    merge_modified(&mut found);
    Ok(Batch { events: found, more, reached: at })
}

/// Whether more than [`QUEUE_SIZE`] events of the subscription wait after the counter `mark`.
async fn missed_events(store: &Store, sub: &Sub, mark: i64) -> R<bool> {
    let (mut at, mut waiting) = (mark, 0);
    for _ in 0..SCAN_BATCHES {
        let rows = store.events_after(sub.account_id, at, SCAN_BATCH).await?;
        waiting += rows.iter().filter(|r| relevant(sub, r)).count();
        match rows.last() {
            Some(r) if waiting <= QUEUE_SIZE && rows.len() == SCAN_BATCH as usize => at = r.seq,
            _ => break,
        }
    }
    Ok(waiting > QUEUE_SIZE)
}

/// One `Notification`. A pull subscription's carries watermarks and `MoreEvents` (`prev` is the watermark asked
/// with), a streaming one's none.
fn write_events(o: &mut Out, ids: &IdCtx, guid: &Uuid, sub_id: &str, prev: Option<i64>, batch: &Batch) {
    let Batch { events: evs, more, reached } = batch;
    o.start("m:Notification", &[]);
    o.el("t:SubscriptionId", sub_id);
    if let Some(prev) = prev {
        o.el("t:PreviousWatermark", &encode_mark(guid, prev));
        o.bool_el("t:MoreEvents", *more);
    }
    if evs.is_empty() && prev.is_some() {
        o.start("t:StatusEvent", &[]);
        o.el("t:Watermark", &encode_mark(guid, *reached));
        o.end("t:StatusEvent");
    }
    // Lab: every id of an event carries a ChangeKey with just the type.
    let folder_key = ids::bare_change_key(ids, ids::Kind::Folder);
    let item_key = ids::bare_change_key(ids, ids::Kind::Item);
    let item_id = |id: i64, created_modseq: i64| ids::encode_stamped(ids, ids::Kind::Item, id, ids::stamp_of(created_modseq), &[]);
    for e in evs {
        let Some(kind) = event_name(e.kind) else { continue };
        let name = format!("t:{kind}");
        o.start(&name, &[]);
        if prev.is_some() {
            o.el("t:Watermark", &encode_mark(guid, e.seq));
        }
        o.el("t:TimeStamp", &DateTime::from_timestamp_millis(e.at_ms).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ").to_string());
        if e.is_folder {
            o.empty("t:FolderId", &[("Id", &ids::encode_folder(ids, e.object_id)), ("ChangeKey", &folder_key)]);
        } else {
            o.empty("t:ItemId", &[("Id", &item_id(e.object_id, e.created_modseq)), ("ChangeKey", &item_key)]);
        }
        o.empty("t:ParentFolderId", &[("Id", &ids::encode_folder(ids, e.parent_id)), ("ChangeKey", &folder_key)]);
        if let (Some(old), Some(parent)) = (e.old_object_id, e.old_parent_id) {
            if e.is_folder {
                o.empty("t:OldFolderId", &[("Id", &ids::encode_folder(ids, old)), ("ChangeKey", &folder_key)]);
            } else {
                o.empty("t:OldItemId", &[("Id", &item_id(old, e.old_created_modseq.unwrap_or_default())), ("ChangeKey", &item_key)]);
            }
            o.empty("t:OldParentFolderId", &[("Id", &ids::encode_folder(ids, parent)), ("ChangeKey", &folder_key)]);
        }
        o.end(&name);
    }
    o.end("m:Notification");
}

pub async fn get_events(ctx: &Ctx, req: &Node) -> R<String> {
    let sub_id = require(req.m("SubscriptionId"), "SubscriptionId")?.trimmed().to_owned();
    let wm = require(req.m("Watermark"), "Watermark")?.trimmed().to_owned();
    let mut o = Out::new();
    open(&mut o, "GetEvents");
    let r: R<String> = async {
        let sub = lookup(&sub_id, ctx.caller.id, true)?;
        if wm.is_empty() {
            return Err(EwsError::new("ErrorInvalidWatermark"));
        }
        let guid = ctx.store().event_guid().await?;
        let mark = decode_mark(&wm, &guid)?;
        // A watermark whose events are gone ends the subscription.
        if !ctx.store().events_kept_since(mark).await? {
            remove(&sub_id);
            return Err(EwsError::msg("ErrorEventNotFound", EVENT_NOT_FOUND));
        }
        let batch = collect(ctx.store(), &sub, mark, MAX_EVENTS).await?;
        let mut x = Out::new();
        write_events(&mut x, &sub.ids, &guid, &sub_id, Some(mark), &batch);
        Ok(x.finish())
    }
    .await;
    message(&mut o, "GetEventsResponseMessage", r);
    close(&mut o, "GetEvents");
    Ok(o.finish())
}

// ------------------------------------------------------------------ streaming

/// One message of the hanging response. `ids` are the subscriptions an error is about.
fn streaming_message(connection: Option<&str>, notifications: Option<&str>, error: Option<(&EwsError, &[String])>) -> Bytes {
    let mut o = Out::new();
    o.start("m:GetStreamingEventsResponse", &[("xmlns:m", NS_M), ("xmlns:t", NS_T)]);
    o.start("m:ResponseMessages", &[]);
    match error {
        Some((e, ids)) => {
            let mut x = Out::new();
            super::error_message(&mut x, "GetStreamingEventsResponseMessage", e);
            let mut list = Out::new();
            list.start("m:ErrorSubscriptionIds", &[]);
            for id in ids {
                list.el("m:SubscriptionId", id);
            }
            list.end("m:ErrorSubscriptionIds");
            let end = "</m:GetStreamingEventsResponseMessage>";
            o.raw(&x.finish().replacen(end, &(list.finish() + end), 1));
        }
        None => {
            o.start("m:GetStreamingEventsResponseMessage", &[("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            if let Some(n) = notifications {
                o.start("m:Notifications", &[]);
                o.raw(n);
                o.end("m:Notifications");
            }
            if let Some(c) = connection {
                o.el("m:ConnectionStatus", c);
            }
            o.end("m:GetStreamingEventsResponseMessage");
        }
    }
    o.end("m:ResponseMessages");
    o.end("m:GetStreamingEventsResponse");
    envelope(Ver::V2017_07_11, &o.finish()).into()
}

/// An open `GetStreamingEvents` connection. Dropping it (also when the client goes away) starts the expiry of its
/// subscriptions.
struct Stream {
    store: Store,
    guid: Uuid,
    connection: u64,
    ids: Vec<String>,
    rx: tokio::sync::broadcast::Receiver<ex_store::ChangeEvent>,
    changed: tokio::sync::watch::Receiver<u64>,
    deadline: tokio::time::Instant,
    /// The next connection status.
    beat: tokio::time::Instant,
    /// Messages to send before anything else.
    queue: VecDeque<Bytes>,
    /// The history may hold events that have not been read.
    dirty: bool,
    closed: bool,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut g = locked();
        for id in &self.ids {
            if let Some(s) = g.get_mut(id).filter(|s| s.connection == Some(self.connection)) {
                s.connection = None;
                s.last_access = Instant::now();
            }
        }
    }
}

/// Errors with the same code are told in one message.
fn queue_errors(queue: &mut VecDeque<Bytes>, errors: Vec<(&'static str, String)>) {
    let mut grouped: Vec<(&'static str, Vec<String>)> = Vec::new();
    for (code, id) in errors {
        match grouped.iter_mut().find(|g| g.0 == code) {
            Some(g) => g.1.push(id),
            None => grouped.push((code, vec![id])),
        }
    }
    for (code, ids) in grouped {
        let text = match code {
            "ErrorNewEventStreamConnectionOpened" => "Another connection was opened against this subscription.",
            "ErrorSubscriptionUnsubscribed" => "The specified subscription was unsubscribed.",
            "ErrorMissedNotificationEvents" => "The subscription has missed events, but will continue service on this connection.",
            "ErrorEventNotFound" => EVENT_NOT_FOUND,
            "ErrorInvalidSubscription" => "Subscription is invalid.",
            _ => "The specified subscription was not found.",
        };
        queue.push_back(streaming_message(None, None, Some((&EwsError::msg(code, text), &ids))));
    }
}

impl Stream {
    /// Takes the subscription for this connection.
    fn register(&mut self, id: &str, owner: i64) -> Result<(), &'static str> {
        // An id that is not of the form of a subscription id (`SubscriptionId.Parse`).
        if B64.decode(id).map_or(true, |b| b.len() != 32) {
            return Err("ErrorInvalidSubscription");
        }
        let mut g = locked();
        expire(&mut g);
        match g.get_mut(id) {
            Some(s) if s.owner == owner && s.streaming => {
                s.connection = Some(self.connection);
                Ok(())
            }
            Some(_) => Err("ErrorInvalidSubscription"),
            None => Err("ErrorSubscriptionNotFound"),
        }
    }

    /// Leaves the subscriptions that were unsubscribed or taken over by a newer connection.
    fn drop_lost(&mut self) {
        let mut errors = Vec::new();
        {
            let g = locked();
            self.ids.retain(|id| match g.get(id) {
                Some(s) if s.connection == Some(self.connection) => true,
                lost => {
                    errors.push((if lost.is_some() { "ErrorNewEventStreamConnectionOpened" } else { "ErrorSubscriptionUnsubscribed" }, id.clone()));
                    false
                }
            });
        }
        queue_errors(&mut self.queue, errors);
    }

    /// Records that the history has been read up to `to`, unless another connection has taken the subscription or
    /// read it meanwhile. The events count as told from here on, whether the client receives them or not.
    // The events leave the queue before they are written.
    fn advance(&self, id: &str, from: i64, to: i64) -> bool {
        match locked().get_mut(id) {
            Some(s) if s.connection == Some(self.connection) && s.mark == from => {
                s.mark = to;
                true
            }
            _ => false,
        }
    }

    /// Reads what waits for the subscriptions into one message of at most [`MAX_STREAM_EVENTS`] events.
    async fn read(&mut self) {
        let (mut x, mut count, mut errors) = (Out::new(), 0, Vec::new());
        for id in self.ids.clone() {
            if count >= MAX_STREAM_EVENTS {
                self.dirty = true;
                break;
            }
            let Some(sub) = locked().get(&id).cloned() else { continue };
            match self.store.events_kept_since(sub.mark).await {
                Ok(true) => {}
                Ok(false) => {
                    remove(&id);
                    self.ids.retain(|i| *i != id);
                    errors.push(("ErrorEventNotFound", id));
                    continue;
                }
                Err(_) => continue,
            }
            let Ok(batch) = collect(&self.store, &sub, sub.mark, MAX_STREAM_EVENTS - count).await else { continue };
            // An overflowing queue is emptied and the subscription goes on.
            if batch.more && missed_events(&self.store, &sub, sub.mark).await.unwrap_or(false) {
                let Ok(last) = self.store.last_event().await else { continue };
                if self.advance(&id, sub.mark, last) {
                    errors.push(("ErrorMissedNotificationEvents", id));
                }
                continue;
            }
            if self.advance(&id, sub.mark, batch.reached) {
                self.dirty |= batch.more;
                if !batch.events.is_empty() {
                    count += batch.events.len();
                    write_events(&mut x, &sub.ids, &self.guid, &id, None, &batch);
                }
            }
        }
        queue_errors(&mut self.queue, errors);
        if count > 0 {
            self.queue.push_back(streaming_message(None, Some(&x.finish()), None));
        }
    }

    /// The next message, `None` when the connection is over.
    async fn next(&mut self) -> Option<Bytes> {
        loop {
            if let Some(b) = self.queue.pop_front() {
                return Some(b);
            }
            if self.closed {
                return None;
            }
            self.drop_lost();
            let now = tokio::time::Instant::now();
            if self.ids.is_empty() || now >= self.deadline {
                self.closed = true;
                self.queue.push_back(streaming_message(Some("Closed"), None, None));
                continue;
            }
            if now >= self.beat {
                self.beat += Duration::from_millis(HEARTBEAT_MS.load(Ordering::Relaxed).max(1));
                if now + Duration::from_secs(1) < self.deadline {
                    self.queue.push_front(streaming_message(Some("OK"), None, None));
                }
                continue;
            }
            if std::mem::take(&mut self.dirty) {
                self.read().await;
                continue;
            }
            let wake = self.beat.min(self.deadline);
            tokio::select! {
                r = self.rx.recv() => self.dirty = match r {
                    Ok(ev) => {
                        let g = locked();
                        self.ids.iter().any(|id| g.get(id).is_some_and(|s| s.account_id == ev.account_id))
                    }
                    // Lagged: anything may have changed.
                    Err(e) => matches!(e, tokio::sync::broadcast::error::RecvError::Lagged(_)),
                },
                _ = self.changed.changed() => {}
                _ = tokio::time::sleep_until(wake) => {}
            }
        }
    }
}

pub async fn get_streaming_events(ctx: Ctx, req: &Node) -> R<Response> {
    let ids_node = require(req.m("SubscriptionIds"), "SubscriptionIds")?;
    let sub_ids: Vec<String> = ids_node.all(NS_T, "SubscriptionId").map(|n| n.trimmed().to_owned()).collect();
    if sub_ids.is_empty() {
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: SubscriptionIds is empty."));
    }
    // A caller cannot hold more subscriptions than this, so a longer list is not worth reading.
    if sub_ids.len() > 10 * MAX_SUBSCRIPTIONS {
        return Err(EwsError::new("ErrorExceededSubscriptionCount"));
    }
    let minutes = req
        .m("ConnectionTimeout")
        .and_then(|n| n.trimmed().parse::<u64>().ok())
        .filter(|m| (1..=30).contains(m))
        .ok_or_else(|| EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: ConnectionTimeout must be between 1 and 30."))?;
    static CONNECTIONS: AtomicU64 = AtomicU64::new(1);
    let now = tokio::time::Instant::now();
    let mut st = Stream {
        store: ctx.store().clone(),
        guid: ctx.store().event_guid().await?,
        connection: CONNECTIONS.fetch_add(1, Ordering::Relaxed),
        ids: Vec::new(),
        rx: ctx.store().subscribe(),
        changed: changed().subscribe(),
        deadline: now + Duration::from_secs(minutes * 60),
        beat: now,
        queue: VecDeque::new(),
        // What happened since the subscription, or since the last connection, is told now.
        dirty: true,
        closed: false,
    };
    let mut errors = Vec::new();
    for id in sub_ids {
        if st.ids.contains(&id) {
            continue;
        }
        match st.register(&id, ctx.caller.id) {
            Ok(()) => st.ids.push(id),
            Err(code) => errors.push((code, id)),
        }
    }
    changed().send_modify(|n| *n += 1);
    // The status first, then the errors (lab).
    if !st.ids.is_empty() {
        st.queue.push_back(streaming_message(Some("OK"), None, None));
        st.beat = now + Duration::from_millis(HEARTBEAT_MS.load(Ordering::Relaxed));
    }
    queue_errors(&mut st.queue, errors);
    let stream = futures_util::stream::unfold(st, |mut st| async move { st.next().await.map(|b| (Ok::<Bytes, std::convert::Infallible>(b), st)) });
    let mut resp = Response::new(Body::from_stream(stream));
    resp.headers_mut().insert(header::CONTENT_TYPE, axum::http::HeaderValue::from_static("text/xml; charset=utf-8"));
    Ok(resp)
}
