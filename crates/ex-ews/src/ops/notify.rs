//! Pull and streaming notifications built on `store.changes` / `store.subscribe()`.
//!
//! The watermark is stateless: (modseq, timestamp of the newest created message, highest folder id). The
//! subscription registry only holds which folders and event types a subscription covers, and its owner.

use super::{close, message, open, require, typed_children};
use crate::{
    Ctx, Ver, envelope,
    error::{EwsError, R},
    ids::{self, IdCtx, Kind},
    render::resolve_folder,
    xml::{NS_M, NS_T, Node, Out},
};
use axum::{body::Body, http::header, response::Response};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use bytes::Bytes;
use chrono::Utc;
use ex_store::{FolderRole, Store};
use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, OnceLock, atomic::{AtomicU64, Ordering}},
    time::{Duration, Instant},
};

const MAX_SUBSCRIPTIONS: usize = 20;
const MAX_EVENTS: usize = 100;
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
}

fn registry() -> &'static Mutex<HashMap<String, Sub>> {
    static R: OnceLock<Mutex<HashMap<String, Sub>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mark {
    modseq: i64,
    ts_ms: i64,
    fid: i64,
}

impl Mark {
    // Clients treat it as opaque: the 24 bytes after the version carry this mark.
    fn encode(&self) -> String {
        let mut b = 1i32.to_le_bytes().to_vec();
        for v in [self.ts_ms, self.fid, self.modseq] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.push(0);
        B64.encode(b)
    }
    fn decode(s: &str) -> R<Self> {
        let b = B64.decode(s.trim()).map_err(|_| EwsError::new("ErrorInvalidWatermark"))?;
        if b.len() != 29 || b[..4] != 1i32.to_le_bytes() {
            return Err(EwsError::new("ErrorInvalidWatermark"));
        }
        let i = |o: usize| i64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]));
        Ok(Self { ts_ms: i(4), fid: i(12), modseq: i(20) })
    }
}

#[derive(Debug)]
struct Event {
    kind: &'static str,
    folder_event: bool,
    /// Generation of the item id (`ids::stamp_of`), 0 for folders.
    stamp: u16,
    id: i64,
    parent: Option<i64>,
    modseq: i64,
    received_ms: i64,
}

fn new_sub_id(ctx_guid: &uuid::Uuid) -> String {
    let mut b = uuid::Uuid::new_v4().as_bytes().to_vec();
    b.extend_from_slice(ctx_guid.as_bytes());
    B64.encode(b)
}

fn lookup(id: &str, owner: i64, refresh: bool) -> R<Sub> {
    let mut g = registry().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    g.retain(|_, s| now.duration_since(s.last_access) < s.timeout);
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

async fn current_mark(store: &Store, aid: i64) -> R<Mark> {
    let fid = store.folders(aid).await?.iter().map(|f| f.id).max().unwrap_or(0);
    Ok(Mark { modseq: store.modseq(aid).await?, ts_ms: Utc::now().timestamp_millis(), fid })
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
        let mark = match req_el.t_text("Watermark") {
            Some(w) if !w.is_empty() => Mark::decode(w)?,
            _ => current_mark(ctx.store(), ctx.aid()).await?,
        };
        let id = new_sub_id(&ctx.ids.guid);
        {
            let mut g = registry().lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            g.retain(|_, s| now.duration_since(s.last_access) < s.timeout);
            if g.values().filter(|s| s.owner == ctx.caller.id).count() >= MAX_SUBSCRIPTIONS {
                return Err(EwsError::new("ErrorExceededSubscriptionCount"));
            }
            g.insert(id.clone(), Sub { owner: ctx.caller.id, account_id: ctx.aid(), ids: ctx.ids.clone(), folders, all, types, timeout: Duration::from_secs(minutes * 60), last_access: now });
        }
        let mut x = Out::new();
        x.el("m:SubscriptionId", &id);
        if !streaming {
            x.el("m:Watermark", &mark.encode());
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
        registry().lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        String::new()
    });
    message(&mut o, "UnsubscribeResponseMessage", r);
    close(&mut o, "Unsubscribe");
    Ok(o.finish())
}

/// Events since `mark` for a subscription; returns (events, more, new "idle" mark).
async fn collect(store: &Store, aid: i64, sub: &Sub, mark: Mark) -> R<(Vec<Event>, bool, Mark)> {
    let cur = store.modseq(aid).await?;
    let all_folders: Vec<_> = store.folders(aid).await?.into_iter().filter(|f| !f.hidden).collect();
    let watched: Vec<i64> = if sub.all { all_folders.iter().map(|f| f.id).collect() } else { sub.folders.clone() };
    let mut evs: Vec<Event> = Vec::new();
    let want = |t: &str| sub.types.contains(t);
    for fid in &watched {
        let Ok(ch) = store.changes(aid, *fid, mark.modseq).await else { continue };
        for it in &ch.changed {
            // Created: entered the folder (delivered, created, copied or moved in) after the mark.
            let created = it.created_modseq > mark.modseq;
            let rec = it.received_at.timestamp_millis();
            if created {
                if want("NewMailEvent") && it.blob.is_some() {
                    evs.push(Event { kind: "NewMailEvent", folder_event: false, id: it.id, stamp: crate::ids::stamp_of(it.created_modseq), parent: Some(*fid), modseq: it.modseq, received_ms: rec });
                }
                if want("CreatedEvent") {
                    evs.push(Event { kind: "CreatedEvent", folder_event: false, id: it.id, stamp: crate::ids::stamp_of(it.created_modseq), parent: Some(*fid), modseq: it.modseq, received_ms: rec });
                }
            } else if want("ModifiedEvent") {
                evs.push(Event { kind: "ModifiedEvent", folder_event: false, id: it.id, stamp: crate::ids::stamp_of(it.created_modseq), parent: Some(*fid), modseq: it.modseq, received_ms: 0 });
            }
        }
        if want("DeletedEvent") {
            for t in &ch.removed {
                evs.push(Event { kind: "DeletedEvent", folder_event: false, stamp: crate::ids::stamp_of(t.created_modseq), id: t.item_id, parent: Some(*fid), modseq: t.modseq, received_ms: 0 });
            }
        }
    }
    // Folder hierarchy events.
    if sub.all || !sub.folders.is_empty() {
        let (rows, _) = store.folder_changes(aid, mark.modseq).await?;
        for f in rows {
            if f.role() == Some(FolderRole::Root) {
                continue;
            }
            let (kind, ok) = if f.deleted || f.hidden {
                ("DeletedEvent", want("DeletedEvent"))
            } else if f.id > mark.fid {
                ("CreatedEvent", want("CreatedEvent"))
            } else {
                ("ModifiedEvent", want("ModifiedEvent"))
            };
            if ok && (sub.all || f.parent_id.is_some_and(|p| sub.folders.contains(&p))) {
                evs.push(Event { kind, folder_event: true, stamp: 0, id: f.id, parent: f.parent_id, modseq: f.modseq, received_ms: 0 });
            }
        }
    }
    evs.sort_by_key(|e| e.modseq);
    let mut more = false;
    if evs.len() > MAX_EVENTS {
        // Cut at a modseq boundary so the watermark of the last event never skips a sibling.
        let boundary = evs[MAX_EVENTS - 1].modseq;
        let keep = evs.iter().rposition(|e| e.modseq <= boundary).map_or(MAX_EVENTS, |p| p + 1);
        more = keep < evs.len();
        evs.truncate(keep);
    }
    let max_fid = all_folders.iter().map(|f| f.id).max().unwrap_or(0).max(mark.fid);
    let idle = Mark { modseq: if more { mark.modseq } else { cur.max(mark.modseq) }, ts_ms: mark.ts_ms, fid: max_fid };
    Ok((evs, more, idle))
}

fn write_events(o: &mut Out, ids: &IdCtx, sub_id: &str, prev: &Mark, evs: &[Event], more: bool, idle: &Mark) {
    o.start("m:Notification", &[]);
    o.el("t:SubscriptionId", sub_id);
    o.el("t:PreviousWatermark", &prev.encode());
    o.bool_el("t:MoreEvents", more);
    if evs.is_empty() {
        o.start("t:StatusEvent", &[]);
        o.el("t:Watermark", &idle.encode());
        o.end("t:StatusEvent");
    }
    let mut ts = prev.ts_ms;
    let mut fid = prev.fid;
    // Lab: every id of an event carries a ChangeKey with just the type.
    let folder_key = ids::bare_change_key(ids, ids::Kind::Folder);
    let item_key = ids::bare_change_key(ids, ids::Kind::Item);
    for e in evs {
        ts = ts.max(e.received_ms);
        if e.folder_event {
            fid = fid.max(e.id);
        }
        let wm = Mark { modseq: e.modseq, ts_ms: ts, fid };
        let name = format!("t:{}", e.kind);
        o.start(&name, &[]);
        o.el("t:Watermark", &wm.encode());
        o.el("t:TimeStamp", &Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string());
        if e.folder_event {
            o.empty("t:FolderId", &[("Id", &ids::encode_folder(ids, e.id)), ("ChangeKey", &folder_key)]);
        } else {
            o.empty("t:ItemId", &[("Id", &ids::encode_stamped(ids, ids::Kind::Item, e.id, e.stamp, &[])), ("ChangeKey", &item_key)]);
        }
        if let Some(p) = e.parent {
            o.empty("t:ParentFolderId", &[("Id", &ids::encode_folder(ids, p)), ("ChangeKey", &folder_key)]);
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
        let mark = Mark::decode(&wm)?;
        let (evs, more, idle) = collect(ctx.store(), sub.account_id, &sub, mark).await?;
        let mut x = Out::new();
        write_events(&mut x, &sub.ids, &sub_id, &mark, &evs, more, &idle);
        Ok(x.finish())
    }
    .await;
    message(&mut o, "GetEventsResponseMessage", r);
    close(&mut o, "GetEvents");
    Ok(o.finish())
}

// ------------------------------------------------------------------ streaming

fn streaming_message(connection: &str, notifications: Option<&str>, error: Option<&EwsError>) -> Vec<u8> {
    let mut o = Out::new();
    o.start("m:GetStreamingEventsResponse", &[("xmlns:m", NS_M), ("xmlns:t", NS_T)]);
    o.start("m:ResponseMessages", &[]);
    match error {
        Some(e) => super::error_message(&mut o, "GetStreamingEventsResponseMessage", e),
        None => {
            o.start("m:GetStreamingEventsResponseMessage", &[("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            if let Some(n) = notifications {
                o.start("m:Notifications", &[]);
                o.raw(n);
                o.end("m:Notifications");
            }
            o.el("m:ConnectionStatus", connection);
            o.end("m:GetStreamingEventsResponseMessage");
        }
    }
    o.end("m:ResponseMessages");
    o.end("m:GetStreamingEventsResponse");
    envelope(Ver::V2017_07_11, &o.finish())
}

struct Stream {
    store: Store,
    subs: Vec<(String, Sub, Mark)>,
    rx: tokio::sync::broadcast::Receiver<ex_store::ChangeEvent>,
    deadline: tokio::time::Instant,
    first: bool,
    closed: bool,
}

pub async fn get_streaming_events(ctx: Ctx, req: &Node) -> R<Response> {
    let ids_node = require(req.m("SubscriptionIds"), "SubscriptionIds")?;
    let sub_ids: Vec<String> = ids_node.all(NS_T, "SubscriptionId").map(|n| n.trimmed().to_owned()).collect();
    if sub_ids.is_empty() {
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: SubscriptionIds is empty."));
    }
    let minutes = req
        .m("ConnectionTimeout")
        .and_then(|n| n.trimmed().parse::<u64>().ok())
        .filter(|m| (1..=30).contains(m))
        .ok_or_else(|| EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: ConnectionTimeout must be between 1 and 30."))?;
    let mut subs = Vec::new();
    for id in &sub_ids {
        match lookup(id, ctx.caller.id, true) {
            Ok(s) => {
                let m = current_mark(ctx.store(), s.account_id).await?;
                subs.push((id.clone(), s, m));
            }
            Err(e) => {
                let body = envelope(ctx.ver, &String::from_utf8_lossy(&streaming_message("Closed", None, Some(&e))));
                let _ = body;
                return Ok(plain(streaming_message("Closed", None, Some(&e))));
            }
        }
    }
    let st = Stream {
        store: ctx.store().clone(),
        subs,
        rx: ctx.store().subscribe(),
        deadline: tokio::time::Instant::now() + Duration::from_secs(minutes * 60),
        first: true,
        closed: false,
    };
    let stream = futures_util::stream::unfold(st, |mut st| async move {
        if st.closed {
            return None;
        }
        if st.first {
            st.first = false;
            return Some((Ok::<Bytes, std::convert::Infallible>(Bytes::from(streaming_message("OK", None, None))), st));
        }
        let hb = Duration::from_millis(HEARTBEAT_MS.load(Ordering::Relaxed));
        let wake = (tokio::time::Instant::now() + hb).min(st.deadline);
        let notify = tokio::select! {
            r = st.rx.recv() => match r {
                Ok(ev) => st.subs.iter().any(|s| s.1.account_id == ev.account_id),
                // Lagged: anything may have changed.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                Err(_) => false,
            },
            _ = tokio::time::sleep_until(wake) => false,
        };
        if tokio::time::Instant::now() >= st.deadline {
            st.closed = true;
            return Some((Ok(Bytes::from(streaming_message("Closed", None, None))), st));
        }
        if !notify {
            return Some((Ok(Bytes::from(streaming_message("OK", None, None))), st));
        }
        let mut x = Out::new();
        let mut any = false;
        for (id, sub, mark) in st.subs.iter_mut() {
            if let Ok((evs, more, idle)) = collect(&st.store, sub.account_id, sub, *mark).await
                && !evs.is_empty()
            {
                let prev = *mark;
                write_events(&mut x, &sub.ids, id, &prev, &evs, more, &idle);
                let last = evs.last().expect("non-empty");
                let ts = evs.iter().map(|e| e.received_ms).max().unwrap_or(0).max(prev.ts_ms);
                *mark = Mark { modseq: last.modseq, ts_ms: ts, fid: idle.fid };
                any = true;
            } else {
                // Nothing for this subscription: skip ahead so the next scan is short.
                if let Ok((_, _, idle)) = collect(&st.store, sub.account_id, sub, *mark).await {
                    *mark = idle;
                }
            }
        }
        if any {
            Some((Ok(Bytes::from(streaming_message("OK", Some(&x.finish()), None))), st))
        } else {
            // A change we do not watch: wait again without emitting.
            Some((Ok(Bytes::new()), st))
        }
    })
    .filter(|r| std::future::ready(!matches!(r, Ok(b) if b.is_empty())));
    let mut resp = Response::new(Body::from_stream(stream));
    resp.headers_mut().insert(header::CONTENT_TYPE, axum::http::HeaderValue::from_static("text/xml; charset=utf-8"));
    Ok(resp)
}

use futures_util::StreamExt;

fn plain(bytes: Vec<u8>) -> Response {
    let mut r = Response::new(Body::from(bytes));
    r.headers_mut().insert(header::CONTENT_TYPE, axum::http::HeaderValue::from_static("text/xml; charset=utf-8"));
    r
}

#[allow(dead_code)]
fn _kinds(_: Kind) {}
