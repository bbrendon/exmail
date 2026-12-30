//! Sync, GetItemEstimate and Ping.
//!
//! State model (see `db.rs`): each collection has a current sync key with the store modseq it maps to, and
//! the previous key with its modseq. A request carrying the current key acknowledges the last response and
//! gets changes after the stored modseq; a request carrying the previous key is a retry and is answered by
//! re-sending the same batch. Whether the client "knows" an item at a given key is derived from the keys at
//! which the item was added / removed (`item_map.known_at` / `gone_at`), so a replayed key re-sends exactly
//! the lost operations. Changes made by the client itself are skipped via `own_modseq`.

use crate::{
    calatt,
    Class, Ctx, Fail, Reply, Res,
    email::{self, Options},
    folders, occurrence, parse_folder_key, pim, status_only, take_root,
};
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use ex_store::{Flags, Folder, FolderRole, Item};
use ex_wbxml::{
    Element,
    tags::{airsync as a, airsyncbase as ab, email as em, getitemestimate as ge, ping as pg},
};
use std::time::Duration;

const DEFAULT_WINDOW: usize = 100;
const MAX_WINDOW: usize = 100;
const MIN_HBI: i64 = 60;
const MAX_HBI: i64 = 3540;
const MAX_FOLDERS: usize = 1000;

/// The next sync key. Exchange numbers keys consecutively for 12.0 and picks a random non-zero value that
/// differs from the previous one for 12.1 and later, so that a client cannot guess the next key.
fn next_key(version: u16, generation: i64, current: i64, previous: Option<i64>) -> i64 {
    if version < 121 {
        return generation;
    }
    loop {
        let k = i64::from(crate::random_nonzero() & 0x7fff_ffff);
        if k != 0 && k != current && Some(k) != previous {
            return k;
        }
    }
}

// ---------------------------------------------------------------------- request model

enum ClientCmd {
    Add { client_id: String, data: Element },
    /// `instance`: `AirSyncBase:InstanceId`, the original start of one occurrence of a series (16.0+).
    Change { server_id: String, data: Element, instance: Option<DateTime<Utc>> },
    Delete { server_id: String, instance: Option<DateTime<Utc>> },
    Fetch { server_id: String },
}

struct CollReq {
    key: Option<i64>,
    /// False for a `{GUID}n` key: the previous (recovery) key is then not accepted.
    allow_recovery: bool,
    id: String,
    get_changes: Option<bool>,
    window: Option<usize>,
    deletes_as_moves: bool,
    options: Option<Options>,
    /// The `Class` of every `Options` element (None when it has none), in request order.
    option_classes: Vec<Option<String>>,
    /// The raw `FilterType` text of every `Options` element, in request order.
    option_filters: Vec<Option<String>>,
    cmds: Vec<ClientCmd>,
    /// The children of `Supported` (code page, local name); `None` when the element is absent.
    supported: Option<Vec<(u8, String)>>,
}

/// `InstanceId` of a Change or Delete: `yyyyMMddTHHmmssZ`. An unparsable one fails the whole request with HTTP 400.
fn instance_of(cmd: &Element) -> Result<Option<DateTime<Utc>>, Fail> {
    let Some(raw) = cmd.text_of(ab::INSTANCE_ID) else { return Ok(None) };
    let parsed = NaiveDateTime::parse_from_str(raw, "%Y%m%dT%H%M%SZ").ok().filter(|_| raw.len() == 16);
    parsed.map(|n| Some(Utc.from_utc_datetime(&n))).ok_or(Fail::new(StatusCode::BAD_REQUEST, 104))
}

/// Whether `SyncCollection.ParseSyncOptions` rejects these `Options` classes (`None` = no `Class`, which takes the
/// folder's) with the Sync protocol error: a class the folder does not allow, the same class twice, or several
/// `Options` for a class other than Email and SMS.
fn options_rejected<'a>(version: u16, folder: &Folder, class: Class, classes: impl IntoIterator<Item = Option<&'a str>>) -> bool {
    let classes: Vec<Option<&str>> = classes.into_iter().collect();
    // The Email folders that take SMS before 14.1 are Inbox, Outbox, Sent Items
    // and the SmsAndChatsSync default folder.
    let sms_folder = matches!(folder.role(), Some(FolderRole::Inbox | FolderRole::Outbox | FolderRole::SentItems))
        || folder.special.as_deref().is_some_and(|k| k.eq_ignore_ascii_case("smsandchatssync"));
    let mut seen: Vec<&str> = Vec::new();
    for oc in &classes {
        let oc = oc.unwrap_or(class.name());
        let legal = oc == class.name() || (class == Class::Email && oc == "SMS" && (version >= 141 || sms_folder));
        if !legal || seen.contains(&oc) || (classes.len() > 1 && oc != "Email" && oc != "SMS") {
            return true;
        }
        seen.push(oc);
    }
    false
}

/// Whether an `Options` carries a `FilterType` Exchange refuses for the collection's class.
///
/// `ParseFilterTypeString` accepts only 0..=10; `ClassSupportsFilterType` rejects 6 and above for Email/SMS (the
/// extended-date-filters extension is not implemented), 1..=3 and 8 and above for Calendar, and everything but 0 and 8
/// for Tasks. Both throw during `ParseSyncOptions`, which `SyncCommand.SyncTheCollection` turns into `Sync/Status 4`
/// for the whole request.
fn filter_rejected(class: Class, option_classes: &[Option<String>], option_filters: &[Option<String>]) -> bool {
    for (oc, ft) in option_classes.iter().zip(option_filters) {
        let Some(text) = ft else { continue };
        let value = text.trim().parse::<i32>().ok().filter(|v| (0..=10).contains(v));
        let Some(v) = value else { return true };
        let c = oc.as_deref().unwrap_or(class.name());
        let ok = match c {
            "Calendar" => matches!(v, 0 | 4..=7),
            "Email" | "SMS" => v < 6,
            // IncompleteFilter is 8.
            "Tasks" => matches!(v, 0 | 8),
            _ => true,
        };
        if !ok {
            return true;
        }
    }
    false
}

fn parse_collection(c: &Element) -> Result<CollReq, Fail> {
    let mut cmds = Vec::new();
    if let Some(commands) = c.find(a::COMMANDS) {
        for cmd in &commands.children {
            let sid = || cmd.text_of(a::SERVER_ID).unwrap_or("").to_owned();
            let data = || cmd.find(a::APPLICATION_DATA).cloned().unwrap_or_else(|| Element::new(a::APPLICATION_DATA));
            match cmd.tag {
                t if t == a::ADD => cmds.push(ClientCmd::Add { client_id: cmd.text_of(a::CLIENT_ID).unwrap_or("").to_owned(), data: data() }),
                t if t == a::CHANGE => cmds.push(ClientCmd::Change { server_id: sid(), data: data(), instance: instance_of(cmd)? }),
                t if t == a::DELETE => cmds.push(ClientCmd::Delete { server_id: sid(), instance: instance_of(cmd)? }),
                t if t == a::FETCH => cmds.push(ClientCmd::Fetch { server_id: sid() }),
                _ => {}
            }
        }
    }
    let key = c.text_of(a::SYNC_KEY).and_then(parse_folder_key);
    Ok(CollReq {
        key: key.map(|k| k.0),
        allow_recovery: key.is_none_or(|k| k.1),
        id: c.text_of(a::COLLECTION_ID).unwrap_or("").to_owned(),
        get_changes: c.find(a::GET_CHANGES).map(|g| g.as_str().is_none_or(|t| t.trim() != "0")),
        window: c.int_of(a::WINDOW_SIZE).filter(|w| *w > 0).map(|w| w as usize),
        // Absent means true.
        deletes_as_moves: c.find(a::DELETES_AS_MOVES).is_none_or(|d| d.as_str().is_none_or(|t| t.trim() != "0")),
        options: c.find(a::OPTIONS).map(Options::parse),
        option_classes: c.find_all(a::OPTIONS).map(|o| o.text_of(a::CLASS).map(str::to_owned)).collect(),
        option_filters: c.find_all(a::OPTIONS).map(|o| o.text_of(a::FILTER_TYPE).map(str::to_owned)).collect(),
        cmds,
        supported: c.find(a::SUPPORTED).map(crate::ghost::supported_of),
    })
}

// ---------------------------------------------------------------------- change computation

enum OpKind {
    Add(Item),
    Change(Item, i64),
    Delete(i64, i64),
}

struct Op {
    modseq: i64,
    /// When the item was delivered: the order a mail batch is sent in (Exchange's `OrderByDeliveryTime`).
    received_at: DateTime<Utc>,
    /// The store item id (also for a Delete, whose tombstone carries it): the tie-break of equal delivery times.
    id: i64,
    kind: OpKind,
}

/// How a change batch is walked.
///
/// Mail folders are walked by delivery time, newest first: `FirstTimeSyncProvider` sorts by `ReceivedTime`
/// descending and seeks to `ReceivedTime <= watermark`, and the ordinary ICS manifest is bound with
/// `ManifestConfigFlags.OrderByDeliveryTime` (`MailboxSyncProvider.GetConfigFlags`). The other item classes keep the
/// change-number (modseq) order of Exchange's plain ICS manifest.
///
/// `fts` marks the first-sync walk: items the client already has are skipped (not reported as changes) and the walk is
/// taken on a modseq snapshot, so mail arriving meanwhile is left to the ordinary sync that follows.
/// `until` is the delivery time of the last operation sent: the page resumes there.
#[derive(Clone, Copy)]
struct Walk {
    newest: bool,
    fts: bool,
    snapshot: Option<i64>,
    until: Option<DateTime<Utc>>,
}

/// Classes of the other collections' items, which a mail collection does not list.
fn is_mail_class(item_class: &str) -> bool {
    let c = item_class.to_ascii_lowercase();
    !["ipm.appointment", "ipm.contact", "ipm.distlist", "ipm.task", "ipm.stickynote", "ipm.activity"].iter().any(|p| c.starts_with(p))
}

fn filter_cutoff(filter_type: i64) -> Option<chrono::DateTime<chrono::Utc>> {
    let days = match filter_type {
        1 => 1,
        2 => 3,
        3 => 7,
        4 => 14,
        5 => 30,
        _ => return None,
    };
    Some(chrono::Utc::now() - chrono::Duration::days(days))
}

/// How many operations of `ops` (in modseq order) one response takes for a window: the window, extended over the operations
/// of one change (they are not split between two responses).
fn take_count(ops: &[Op], window: usize) -> usize {
    let mut take = ops.len().min(window);
    while take > 0 && take < ops.len() && ops[take].modseq == ops[take - 1].modseq {
        take += 1;
    }
    take
}

/// Operations the client at `key` is missing for this folder, in the walk's order, and the mailbox modseq. Only as many
/// changes as the answer needs are read: for a modseq walk the result holds every operation up to the end of the first
/// `window` operations (and of the change they end with) and at least one after them when there is one; for a
/// delivery-time walk it holds at least one operation beyond the window when the folder has one. `window == 0` asks
/// for the first operation only, `usize::MAX` for all of them.
#[allow(clippy::too_many_arguments)]
async fn compute_ops(ctx: &Ctx, short: &str, folder: &Folder, class: Class, base: i64, key: i64, opts: &Options, window: usize, walk: Walk) -> Result<(Vec<Op>, i64), Fail> {
    // A device in quarantine gets no server changes (`IsInQuarantinedState`, no quarantine mail)
    if ctx.quarantined {
        return Ok((Vec::new(), base));
    }
    if walk.newest {
        compute_ops_by_delivery(ctx, short, folder, class, base, key, opts, window, walk).await
    } else {
        compute_ops_by_modseq(ctx, short, folder, class, base, key, opts, window, window.saturating_mul(4).clamp(OPS_PAGE_MIN, OPS_PAGE_MAX) as i64).await
    }
}

/// Changes read per attempt at the start; an attempt that cannot fill the window (most of what it read is filtered out
/// or already known to the device) reads four times as many.
const OPS_PAGE_MIN: usize = 512;
const OPS_PAGE_MAX: usize = 1 << 16;

#[allow(clippy::too_many_arguments)]
async fn compute_ops_by_modseq(ctx: &Ctx, short: &str, folder: &Folder, class: Class, base: i64, key: i64, opts: &Options, window: usize, mut limit: i64) -> Result<(Vec<Op>, i64), Fail> {
    // A time filter: the changed items the device has not got and that are older than it are dropped below, so the store
    // is asked for those delivered since the cutoff and those the device knows (the rest cannot produce an operation).
    let cutoff = (class == Class::Email).then(|| filter_cutoff(opts.filter_type)).flatten();
    let known = if cutoff.is_some() { ctx.dev.known_item_ids(short).await? } else { Vec::new() };
    loop {
        let ch = ctx.store().changes_limited_recent(ctx.aid(), folder.id, base, limit, cutoff.map(|c| (c, known.as_slice()))).await?;
        // `changes_limited` returns the first `limit` changed items and the first `limit` removals: everything up to the
        // last modseq of a list that hit the limit is complete (that modseq itself may continue beyond it).
        let mut horizon = i64::MAX;
        if ch.changed.len() as i64 >= limit {
            horizon = horizon.min(ch.changed.last().map_or(i64::MAX, |i| i.modseq));
        }
        if ch.removed.len() as i64 >= limit {
            horizon = horizon.min(ch.removed.last().map_or(i64::MAX, |t| t.modseq));
        }
        let (mut ops, modseq) = ops_of(ctx, short, class, base, key, cutoff, ch, false).await?;
        if horizon == i64::MAX {
            return Ok((ops, modseq));
        }
        ops.retain(|o| o.modseq < horizon);
        if take_count(&ops, window) < ops.len() {
            return Ok((ops, modseq));
        }
        limit = limit.saturating_mul(4);
    }
}

/// A delivery-time page: the store returns `limit` operations ordered by delivery time, newest first, from `until`
/// (the delivery time of the last operation sent) and up to `snapshot` (the first-sync modseq). When the page cannot
/// fill the window because the class or time filter dropped part of it, four times as many operations are read.
#[allow(clippy::too_many_arguments)]
async fn compute_ops_by_delivery(ctx: &Ctx, short: &str, folder: &Folder, class: Class, base: i64, key: i64, opts: &Options, window: usize, walk: Walk) -> Result<(Vec<Op>, i64), Fail> {
    let cutoff = (class == Class::Email).then(|| filter_cutoff(opts.filter_type)).flatten();
    let known = if cutoff.is_some() { ctx.dev.known_item_ids(short).await? } else { Vec::new() };
    let want = window.max(1);
    let mut limit = want.saturating_mul(4).clamp(OPS_PAGE_MIN, OPS_PAGE_MAX) as i64;
    loop {
        let ch = ctx
            .store()
            .changes_page_by_delivery(ctx.aid(), folder.id, base, walk.snapshot, walk.until, limit, cutoff.map(|c| (c, known.as_slice())))
            .await?;
        // A full list may continue beyond the page; read further until the window is filled or the folder is exhausted.
        let truncated = ch.changed.len() as i64 >= limit || ch.removed.len() as i64 >= limit;
        let (ops, modseq) = ops_of(ctx, short, class, base, key, cutoff, ch, walk.fts).await?;
        if ops.len() > window || !truncated || limit >= OPS_PAGE_MAX as i64 {
            return Ok((ops, modseq));
        }
        limit = (limit * 4).min(OPS_PAGE_MAX as i64);
    }
}

#[allow(clippy::too_many_arguments)]
async fn ops_of(ctx: &Ctx, short: &str, class: Class, base: i64, key: i64, cutoff: Option<chrono::DateTime<chrono::Utc>>, ch: ex_store::Changes, fts: bool) -> Result<(Vec<Op>, i64), Fail> {
    let mut ids: Vec<i64> = ch.changed.iter().map(|i| i.id).collect();
    ids.extend(ch.removed.iter().map(|t| t.item_id));
    let rows = ctx.dev.item_rows(short, &ids).await?;
    let mut ops = Vec::new();
    for item in ch.changed {
        // Exchange (live): a mail collection carries messages only; the calendar item a declined meeting leaves in
        // Deleted Items is not part of it.
        if class == Class::Email && !is_mail_class(&item.item_class) {
            continue;
        }
        let row = rows.get(&item.id);
        let known = row.is_some_and(|r| r.known(key));
        if known && row.is_some_and(|r| r.own_modseq == Some(item.modseq)) {
            continue;
        }
        if fts {
            // An item the client's manifest already holds is skipped,
            // not reported again (the first walk only fills the client's view of the folder).
            if known {
                continue;
            }
            if cutoff.is_some_and(|c| item.received_at < c) {
                continue;
            }
            ops.push(Op { modseq: item.modseq, received_at: item.received_at, id: item.id, kind: OpKind::Add(item) });
            continue;
        }
        // `created_modseq` is when the item entered this folder (insert, copy, move in): newer than the
        // client's watermark means new to the client (Add), otherwise Change. The device table only
        // corrects the two cases `created_modseq` cannot know: an item that left and came back between two
        // syncs is still held by the client under its ServerId (a Change, not a duplicate Add), and an item
        // older than the watermark the client never received (outside the email filter, device state reset)
        // is an Add when it changes.
        let is_add = match (item.created_modseq > base, known) {
            (true, true) => false,
            (false, false) => true,
            (by_created, _) => by_created,
        };
        let received_at = item.received_at;
        let id = item.id;
        if is_add {
            if cutoff.is_some_and(|c| item.received_at < c) {
                continue;
            }
            ops.push(Op { modseq: item.modseq, received_at, id, kind: OpKind::Add(item) });
        } else {
            let n = row.map_or(0, |r| r.n);
            ops.push(Op { modseq: item.modseq, received_at, id, kind: OpKind::Change(item, n) });
        }
    }
    if !fts {
        for t in ch.removed {
            if let Some(r) = rows.get(&t.item_id).filter(|r| r.known(key)) {
                ops.push(Op { modseq: t.modseq, received_at: t.received_at, id: t.item_id, kind: OpKind::Delete(t.item_id, r.n) });
            }
        }
    }
    // Non-mail callers send this order; a mail walk is re-sorted by delivery time in `sort_ops`.
    ops.sort_by_key(|o| o.modseq);
    Ok((ops, ch.modseq))
}

/// Orders a batch the way its caller sends it: non-mail batches by change number, mail batches by delivery time,
/// newest first (with the store item id as the tie-break, so a page is deterministic).
fn sort_ops(ops: &mut [Op], newest: bool) {
    if newest {
        ops.sort_by(|a, b| b.received_at.cmp(&a.received_at).then_with(|| b.id.cmp(&a.id)));
    } else {
        ops.sort_by_key(|o| o.modseq);
    }
}

// ---------------------------------------------------------------------- hanging (Ping and Sync Wait)

/// How often a waiting request looks at the mailbox's change counter in `eas.db`.
const WAKE_POLL: Duration = Duration::from_secs(3);

enum Hang {
    Changed(Vec<String>),
    Timeout,
    Hierarchy,
    /// A newer hanging request of the same command type from the same device took over.
    Stolen,
}

async fn hierarchy_dirty(ctx: &Ctx) -> Result<bool, Fail> {
    let dev = ctx.dev.device().await?;
    let (rows, _) = folders::hierarchy_changes(ctx, dev.hier_modseq).await?;
    for f in rows.iter().filter(|f| folders::is_visible(f)) {
        let row = ctx.dev.folder_row(f.id).await?;
        if folders::is_gone(f) && row.as_ref().is_none_or(|r| !r.known(dev.hier_key)) {
            continue;
        }
        // An unknown visible folder, or a known one whose
        // FolderCommand.ComputeChangeTrackingHash (name, parent) changed.
        let Some(row) = row.filter(|r| r.known(dev.hier_key)) else { return Ok(true) };
        if folders::is_gone(f) {
            return Ok(true);
        }
        if row.signature_at(dev.hier_key).is_some_and(|s| s != folders::signature(f)) {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn hierarchy_required(ctx: &Ctx) -> Result<bool, Fail> {
    if ctx.dev.device().await?.hier_key == 0 {
        return Ok(true);
    }
    hierarchy_dirty(ctx).await
}

/// Waits until one of the collections has changes, the hierarchy changes, or `secs` pass.
async fn hang(ctx: &Ctx, command: &'static str, shorts: &[String], secs: u64) -> Result<Hang, Fail> {
    let slot = ctx.db.take_hang(ctx.aid(), &format!("{}:{}", ctx.dev.device_id, ctx.query.device_type), command);
    // Subscribe before the first check so nothing slips in between.
    let mut rx = ctx.store().subscribe();
    // A wipe or a removal ordered from the CLI (another process) is noticed by polling the mailbox's change counter.
    let mut wake_rx = ctx.db.subscribe_wake();
    let wake_gen = ctx.db.wake_gen(ctx.aid()).await.unwrap_or(0);
    let mut poll = tokio::time::interval_at(tokio::time::Instant::now() + WAKE_POLL, WAKE_POLL);
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    let mut watched: Vec<(String, Folder)> = Vec::new();
    for s in shorts {
        if let Some(f) = folders::resolve(ctx, s).await? {
            watched.push((s.clone(), f));
        }
    }
    loop {
        let mut changed = Vec::new();
        for (short, folder) in &watched {
            let coll = ctx.dev.collection(short).await?;
            let pending = match coll.filter(|c| c.sync_key != 0) {
                // Never synced: the client has to Sync it first, which counts as a change if it has items.
                None => ctx.store().folder_counts(ctx.aid(), folder.id).await?.total > 0,
                // Cheap check first: nothing newer than the watermark means nothing to do.
                Some(c) if !ctx.store().has_changes(ctx.aid(), folder.id, c.modseq).await? => false,
                Some(c) => {
                    let opts = c.options.as_deref().and_then(|o| serde_json::from_str::<Options>(o).ok()).unwrap_or_default();
                    let class = Class::of(folder);
                    let newest = class == Class::Email && folder.role() != Some(FolderRole::DeletedItems);
                    let walk = Walk {
                        newest,
                        fts: c.fts_snapshot.is_some(),
                        snapshot: c.fts_snapshot.or(c.page_snapshot),
                        until: c.page_until,
                    };
                    let (ops, _) = compute_ops(ctx, short, folder, class, c.modseq, c.sync_key, &opts, 0, walk).await?;
                    !ops.is_empty()
                }
            };
            if pending {
                changed.push(short.clone());
            }
        }
        if !changed.is_empty() {
            return Ok(Hang::Changed(changed));
        }
        loop {
            let next = tokio::select! {
                r = tokio::time::timeout_at(deadline, rx.recv()) => r,
                () = slot.stolen.notified() => return Ok(Hang::Stolen),
                w = wake_rx.recv() => {
                    // Another mailbox, or missed events (the counter poll sees those): keep waiting.
                    if matches!(w, Ok(a) if a == ctx.aid()) {
                        return Ok(Hang::Hierarchy);
                    }
                    continue;
                }
                _ = poll.tick() => {
                    if ctx.db.wake_gen(ctx.aid()).await.is_ok_and(|g| g != wake_gen) {
                        return Ok(Hang::Hierarchy);
                    }
                    continue;
                }
            };
            match next {
                Err(_) => return Ok(Hang::Timeout),
                Ok(Ok(ev)) if ev.account_id != ctx.aid() => continue,
                Ok(Ok(ev)) => match ev.folder_id {
                    None => {
                        if hierarchy_dirty(ctx).await? {
                            return Ok(Hang::Hierarchy);
                        }
                    }
                    Some(fid) if watched.iter().any(|(_, f)| f.id == fid) => break,
                    Some(_) => continue,
                },
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => break,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    tokio::time::sleep_until(deadline).await;
                    return Ok(Hang::Timeout);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------- Sync

fn collection_response(ctx: &Ctx, id: &str, key: Option<i64>, status: i64) -> Element {
    let mut c = Element::new(a::COLLECTION);
    if ctx.version < 121 {
        c.push(Element::text(a::CLASS, "Email"));
    }
    if let Some(k) = key {
        c.push(Element::text(a::SYNC_KEY, k));
    }
    c.push(Element::text(a::COLLECTION_ID, id));
    c.push(Element::text(a::STATUS, status));
    c
}

fn sync_status(n: i64) -> Reply {
    status_only(a::SYNC, a::STATUS, n)
}

/// Names and order of the children of `Collection`.
const COLLECTION_CHILDREN: [&str; 11] =
    ["Class", "SyncKey", "NotifyGUID", "CollectionId", "Supported", "DeletesAsMoves", "GetChanges", "WindowSize", "ConversationMode", "Options", "Commands"];

/// One `BodyPreference`/`BodyPartPreference`: `Type` first and required, then the optional properties in the order
/// of the schema, each within its range.
fn body_preference_ok(e: &Element) -> bool {
    let uint = |e: &Element| e.as_str().and_then(|t| t.trim().parse::<u32>().ok());
    let mut order = -1i64;
    let mut has_type = false;
    for c in &e.children {
        let idx = match c.tag {
            t if t == ab::TYPE => {
                has_type = true;
                0
            }
            t if t == ab::TRUNCATION_SIZE => 1,
            t if t == ab::ALL_OR_NONE => 2,
            t if t == ab::PREVIEW => 3,
            _ => return false,
        };
        if idx <= order {
            return false;
        }
        order = idx;
        let ok = match c.tag {
            t if t == ab::TYPE => uint(c).is_some_and(|v| (1..=4).contains(&v)),
            t if t == ab::TRUNCATION_SIZE => uint(c).is_some(),
            t if t == ab::ALL_OR_NONE => matches!(c.as_str().unwrap_or(""), "0" | "1" | "true" | "false"),
            t if t == ab::PREVIEW => uint(c).is_some_and(|v| v <= 255),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    has_type
}

/// Whether one Sync `Options` element is valid for the request's protocol version.
///
/// Exchange validates the request XML against `$SchemaDirectory\v<version>\*.xsd` before the command runs
/// (`Validator.ValidateXml`), so an element the version's `sync-request.xsd` does not list, a value outside its
/// range or a repeated single-valued element fails the whole request with `Sync/Status 4`. 12.x knows only
/// FilterType, BodyPreference, Conflict, MIMESupport and MIMETruncation; 14.0 adds Class, BodyPartPreference,
/// MaxItems and RightsManagementSupport.
fn options_schema_ok(version: u16, o: &Element) -> bool {
    use ex_wbxml::tags::rightsmanagement::RIGHTS_MANAGEMENT_SUPPORT;
    let uint = |e: &Element| e.as_str().and_then(|t| t.trim().parse::<u32>().ok());
    let once = |seen: &mut Vec<ex_wbxml::Tag>, tag| {
        let fresh = !seen.contains(&tag);
        seen.push(tag);
        fresh
    };
    let mut seen: Vec<ex_wbxml::Tag> = Vec::new();
    for c in &o.children {
        let ok = match c.tag {
            t if t == a::FILTER_TYPE => uint(c).is_some_and(|v| v <= 8) && once(&mut seen, t),
            t if t == ab::BODY_PREFERENCE => body_preference_ok(c),
            t if t == a::CONFLICT => uint(c).is_some_and(|v| v <= 255),
            t if t == a::MIME_SUPPORT => uint(c).is_some_and(|v| v <= 2) && once(&mut seen, t),
            t if t == a::MIME_TRUNCATION => uint(c).is_some_and(|v| v <= 8) && once(&mut seen, t),
            t if version >= 140 && t == a::CLASS => once(&mut seen, t),
            t if version >= 140 && t == ab::BODY_PART_PREFERENCE => body_preference_ok(c) && once(&mut seen, t),
            t if version >= 140 && t == a::MAX_ITEMS => uint(c).is_some_and(|v| v >= 1) && once(&mut seen, t),
            t if version >= 140 && t == RIGHTS_MANAGEMENT_SUPPORT => {
                matches!(c.as_str().unwrap_or(""), "0" | "1" | "true" | "false") && once(&mut seen, t)
            }
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    // The schema's `xs:choice` accepts an empty `Options` (lab: `<Options/>` is a valid no-op collection).
    true
}

/// The structural rules Exchange's Sync request validator applies (anything it rejects is `Sync/Status 4`).
fn request_is_valid(version: u16, root: &Element) -> bool {
    // Sync/Status 4 (ProtocolError), not an out-of-range value.
    let uint = |e: &Element| e.as_str().is_some_and(|t| t.trim().parse::<u32>().is_ok());
    let Some(first) = root.children.first() else { return false };
    let has_collections = first.tag == a::COLLECTIONS;
    if !has_collections && version < 121 {
        return false;
    }
    for child in &root.children {
        let ok = match child.tag {
            t if t == a::COLLECTIONS => true,
            t if t == a::WAIT || t == a::HEARTBEAT_INTERVAL => version > 120 && uint(child),
            t if t == a::WINDOW_SIZE => uint(child),
            t if t == a::PARTIAL => child.as_str().is_none_or(str::is_empty),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    if root.has(a::WAIT) && root.has(a::HEARTBEAT_INTERVAL) {
        return false;
    }
    if root.has(a::PARTIAL) {
        // `Partial` cannot be the only child of `Sync`.
        if root.children.len() == 1 {
            return false;
        }
    } else if !has_collections {
        return false;
    }
    if !has_collections {
        return true;
    }
    if first.children.is_empty() {
        return false;
    }
    let mut seen: Vec<&str> = Vec::new();
    for c in &first.children {
        if c.tag != a::COLLECTION || c.children.is_empty() || !c.has(a::SYNC_KEY) || !c.has(a::COLLECTION_ID) {
            return false;
        }
        let mut at = 0;
        for child in &c.children {
            let Some(name) = child.tag.name() else { return false };
            if child.tag.page != 0 {
                return false;
            }
            let Some(pos) = COLLECTION_CHILDREN[at..].iter().position(|n| *n == name) else { return false };
            at += pos;
            if name != "Options" {
                at += 1;
            }
            let ok = match name {
                "Class" => match child.as_str().unwrap_or("") {
                    "Calendar" | "Email" | "Contacts" | "Tasks" => true,
                    "Notes" => version >= 140,
                    _ => false,
                },
                "WindowSize" => uint(child),
                // Empty text means "on"; otherwise exactly "1" or "0"
                // (no trimming) or the request fails with Status 4. Before 12.1 the two are ignored.
                "DeletesAsMoves" | "GetChanges" if version < 121 => true,
                "DeletesAsMoves" | "GetChanges" | "ConversationMode" => child.as_str().is_none_or(|t| matches!(t, "" | "0" | "1")),
                // 12.x allows one Options, 14.0 and later two (one per class, Email and SMS).
                "Options" => {
                    c.find_all(a::OPTIONS).count() <= if version >= 140 { 2 } else { 1 } && options_schema_ok(version, child)
                }
                _ => true,
            };
            if !ok {
                return false;
            }
        }
        let id = c.text_of(a::COLLECTION_ID).unwrap_or("");
        if id.is_empty() || seen.contains(&id) {
            return false;
        }
        seen.push(id);
    }
    true
}

pub async fn sync(ctx: &Ctx, body: Option<Element>, raw: &[u8]) -> Res {
    // An empty request repeats the previous one (clients do this for pure long polls).
    let mut replayed = false;
    let root = match body {
        Some(r) if r.tag == a::SYNC => r,
        Some(_) => return Ok(sync_status(4)),
        None => {
            let dev = ctx.dev.device().await?;
            match dev.last_sync_request.as_deref().map(ex_wbxml::decode) {
                Some(Ok(r)) => {
                    replayed = true;
                    r
                }
                _ => return Ok(sync_status(13)),
            }
        }
    };
    if !request_is_valid(ctx.version, &root) {
        return Ok(sync_status(4));
    }
    let Some(colls_el) = root.find(a::COLLECTIONS) else {
        // Partial without a cached full request.
        return Ok(sync_status(13));
    };
    let reqs: Vec<CollReq> = colls_el.find_all(a::COLLECTION).map(parse_collection).collect::<Result<_, _>>()?;
    if reqs.len() > MAX_FOLDERS {
        return Ok(sync_status(15));
    }
    if reqs.len() > 1 && ctx.version < 121 {
        return Ok(sync_status(4));
    }
    let has_cmds = reqs.iter().any(|r| !r.cmds.is_empty());
    // A collection id that is not a folder id at all is rejected while the request is read, before that check.
    let malformed = |id: &str| id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit());
    if reqs.iter().any(|r| malformed(&r.id) && !(r.id == folders::RECIPIENT_INFO_ID && ctx.version >= 140)) {
        return Ok(sync_status(4));
    }
    if ctx.version >= 121 && hierarchy_required(ctx).await? {
        return Ok(sync_status(12));
    }

    // Wait (minutes) or HeartbeatInterval (seconds).
    let mut hang_secs: Option<u64> = None;
    if let Some(w) = root.int_of(a::WAIT) {
        if !(1..=59).contains(&w) {
            let limit = if w < 1 { 1 } else { 59 };
            return Ok(Reply::Xml(Element::new(a::SYNC).with(Element::text(a::STATUS, 14)).with(Element::text(a::LIMIT, limit))));
        }
        hang_secs = Some(w as u64 * 60);
    }
    if let Some(h) = root.int_of(a::HEARTBEAT_INTERVAL) {
        if !(MIN_HBI..=MAX_HBI).contains(&h) {
            let limit = h.clamp(MIN_HBI, MAX_HBI);
            return Ok(Reply::Xml(Element::new(a::SYNC).with(Element::text(a::STATUS, 14)).with(Element::text(a::LIMIT, limit))));
        }
        hang_secs = Some(h as u64);
    }
    let global_window = root.int_of(a::WINDOW_SIZE).filter(|w| *w > 0).map(|w| w as usize);

    if let Some(secs) = hang_secs.filter(|_| !has_cmds && reqs.iter().all(|r| r.key.is_some_and(|k| k != 0))) {
        // Only hang when every key is the current one; otherwise there is something to answer right away.
        let mut current = true;
        for r in &reqs {
            match ctx.dev.collection(&r.id).await? {
                Some(c) if Some(c.wire()) == r.key => {}
                _ => current = false,
            }
        }
        if current {
            let shorts: Vec<String> = reqs.iter().map(|r| r.id.clone()).collect();
            match hang(ctx, "Sync", &shorts, secs).await? {
                Hang::Hierarchy => return Ok(sync_status(12)),
                Hang::Stolen => return Ok(sync_status(16)),
                Hang::Changed(_) | Hang::Timeout => {}
            }
        }
    }

    let _guard = ctx.db.lock(ctx.aid(), &ctx.dev.device_id).await;
    let mut remaining = global_window.map_or(MAX_WINDOW, |w| w.clamp(1, MAX_WINDOW));
    let mut out = Element::new(a::COLLECTIONS);
    for r in &reqs {
        match process_collection(ctx, r, remaining, global_window.is_some()).await? {
            Outcome::Null => {}
            Outcome::Collection(el, used) => {
                remaining = remaining.saturating_sub(used);
                out.push(el);
            }
            // A protocol error or a missing folder aborts the whole request.
            Outcome::Global(status) => return Ok(sync_status(status)),
        }
    }
    // An answer that moved no key
    // (every collection was a null sync) to a request that was not itself replayed lets the client send an empty
    // request next time (ClientCanSendUpEmptyRequests); otherwise the flag drops.
    if !replayed {
        if out.children.is_empty() && !raw.is_empty() {
            ctx.dev.set_last_sync_request(raw).await?;
        } else {
            ctx.dev.clear_last_sync_request().await?;
        }
    }
    if out.children.is_empty() {
        // Nothing to say at all: an empty HTTP 200.
        return Ok(Reply::Empty);
    }
    Ok(Reply::Xml(Element::new(a::SYNC).with(out)))
}

enum Outcome {
    /// Nothing to report and no state to move: the collection is left out of the response.
    Null,
    /// The `Collection` element and the number of operations it used from the window.
    Collection(Element, usize),
    /// `Sync/Status n` for the whole request.
    Global(i64),
}

async fn process_collection(ctx: &Ctx, c: &CollReq, remaining: usize, _global: bool) -> Result<Outcome, Fail> {
    if c.id == folders::RECIPIENT_INFO_ID && ctx.version >= 140 {
        return recipient_info_collection(ctx, c).await;
    }
    let Some(folder) = folders::resolve(ctx, &c.id).await? else {
        // A collection id that is no mailbox folder id at all (such as "RI" before 14.0) is a protocol error;
        // a well-formed one that no longer exists is ObjectNotFound.
        let numeric = !c.id.is_empty() && c.id.bytes().all(|b| b.is_ascii_digit());
        return Ok(Outcome::Global(if numeric { 8 } else { 4 }));
    };
    let class = Class::of(&folder);
    let short = c.id.as_str();
    if let Some(list) = &c.supported
        && !crate::ghost::supported_valid(class, ctx.version, list, c.key == Some(0))
    {
        return Ok(Outcome::Global(4));
    }
    let Some(client_key) = c.key else {
        // A key that is not a number: InvalidSyncKey, echoing the (still zero) parsed key.
        return Ok(Outcome::Collection(collection_response(ctx, short, Some(0), 3), 0));
    };
    let coll = ctx.dev.ensure_collection(short).await?;
    let new_key = coll.sync_key.max(coll.prev_key.unwrap_or(0)) + 1;
    let new_wire = next_key(ctx.version, new_key, coll.wire(), coll.prev_wire());
    if folder.role() == Some(FolderRole::Drafts) && ctx.version < 160 {
        // Drafts is not synchronised before 16.0: key 0 gets a fresh key, any other key is echoed, no changes.
        if client_key == 0 {
            ctx.dev.reset_collection(short).await?;
            ctx.dev.set_collection(short, (new_key, new_wire), 0, None).await?;
            return Ok(Outcome::Collection(collection_response(ctx, short, Some(new_wire), 1), 0));
        }
        return Ok(Outcome::Collection(collection_response(ctx, short, Some(client_key), 1), 0));
    }

    // BodyPartPreference whose type is not HTML is Status 164 for the whole request, the same type twice Status 4.
    if let Some(status) = c.options.as_ref().and_then(|o| o.body_part_error) {
        return Ok(Outcome::Global(status));
    }
    if options_rejected(ctx.version, &folder, class, c.option_classes.iter().map(Option::as_deref)) {
        return Ok(Outcome::Global(4));
    }
    // The FilterType is parsed and checked for the class in the same ParseSyncOptions pass.
    if filter_rejected(class, &c.option_classes, &c.option_filters) {
        return Ok(Outcome::Global(4));
    }

    let stored_options: Options = coll.options.as_deref().and_then(|o| serde_json::from_str(o).ok()).unwrap_or_default();
    let options_unchanged = c
        .options
        .as_ref()
        .is_none_or(|o| serde_json::to_string(o).ok() == serde_json::to_string(&stored_options).ok());
    let opts = match &c.options {
        Some(o) => {
            ctx.dev.set_collection_options(short, &serde_json::to_string(o).unwrap_or_default()).await?;
            o.clone()
        }
        None => coll.options.as_deref().and_then(|o| serde_json::from_str(o).ok()).unwrap_or_default(),
    };

    if client_key == 0 {
        if !c.cmds.is_empty() {
            return Ok(Outcome::Global(4));
        }
        ctx.dev.reset_collection(short).await?;
        ctx.dev.set_collection(short, (new_key, new_wire), 0, None).await?;
        let names = c.supported.as_ref().map(|l| l.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>());
        ctx.dev.set_collection_supported(short, names.and_then(|n| serde_json::to_string(&n).ok()).as_deref()).await?;
        return Ok(Outcome::Collection(collection_response(ctx, short, Some(new_wire), 1), 0));
    }
    // From here on `client_key` is the generation the presented key stands for (keys carry no order).
    // An unknown key is answered InvalidSyncKey and recorded as the recovery key; the next request with that
    // key and no client operations recovers to the last completed state (`SyncCollection.VerifySyncKey`, "R").
    let (base, recovery, client_key) = if client_key == coll.wire() {
        (coll.modseq, false, coll.sync_key)
    } else if c.allow_recovery && Some(client_key) == coll.prev_wire() {
        (coll.prev_modseq.unwrap_or(0), true, coll.prev_key.unwrap_or(0))
    } else if c.allow_recovery && c.cmds.is_empty() && coll.recovery_key == Some(client_key) {
        // Exchange records the invalid key and, on the next request without client operations, recovers to the state
        // of the last completed sync (SyncCollection.Recover / SyncCommand RecoverySyncKey); that state has nothing
        // new for the client, so the answer is a null sync. A stale key with commands stays InvalidSyncKey.
        (coll.modseq, false, coll.sync_key)
    } else {
        ctx.dev.set_recovery_key(short, Some(client_key)).await?;
        return Ok(Outcome::Collection(collection_response(ctx, short, Some(client_key), 3), 0));
    };
    ctx.dev.set_recovery_key(short, None).await?;

    // 1. Client changes.
    let mut responses = Element::new(a::RESPONSES);
    // A Change of an item the same request deleted is not answered (the item is already gone).
    let mut deleted: Vec<String> = Vec::new();
    for cmd in &c.cmds {
        apply_command(ctx, c, &folder, class, client_key, &opts, cmd, &mut responses, &mut deleted).await?;
    }

    // 2. Server changes.
    let want = c.get_changes.unwrap_or(true);
    let window = c.window.unwrap_or(DEFAULT_WINDOW).min(MAX_WINDOW).min(remaining.max(1));
    // Mail is walked by delivery time, newest first; the other classes keep the change-number order.
    let newest = class == Class::Email && folder.role() != Some(FolderRole::DeletedItems);
    // The walk state of the key the client presented (a retry resumes the batch walk it already had).
    let (mut fts, mut snapshot, until) = if recovery {
        (coll.prev_fts_snapshot, coll.prev_page_snapshot, coll.prev_page_until)
    } else {
        (coll.fts_snapshot, coll.page_snapshot, coll.page_until)
    };
    let prev_page = (fts, snapshot, until);
    // A new delivery walk is taken on a snapshot of the mailbox: items arriving while its pages are built are left to
    // the sync that follows, so a long walk can neither repeat nor skip them. The first delivery of a collection is
    // Exchange's FirstTimeSyncProvider walk (newest first, current items only), also taken on a mailbox snapshot
    // (FolderSync.ProcessFilterSettingsChanged / MarkFirstTimeSyncAsComplete).
    if newest && !recovery && want && remaining > 0 && until.is_none() {
        let snap = ctx.store().modseq(ctx.aid()).await?;
        snapshot = Some(snap);
        if fts.is_none() && coll.modseq == 0 {
            fts = Some(snap);
        }
    }
    let walk = Walk { newest, fts: fts.is_some(), snapshot: if newest { snapshot } else { None }, until };
    let (mut ops, now_modseq) = if want && remaining > 0 {
        compute_ops(ctx, short, &folder, class, base, client_key, &opts, window, walk).await?
    } else {
        (Vec::new(), base)
    };
    sort_ops(&mut ops, newest);
    // A request that neither carries commands nor different Options, for a key that is current, and for which the folder
    // has nothing new, is a "null sync": no new key is issued and the collection is not answered. It is also where a
    // delivery-time first walk ends when its last page was full (`IsLogicallyEmptyResponse`): the answer that exhausts it
    // records the snapshot as the watermark.
    if ctx.version >= 121 && !recovery && c.cmds.is_empty() && options_unchanged && ops.is_empty() {
        if want && remaining > 0 && let Some(snapshot) = fts {
            ctx.dev.complete_collection_page(short, snapshot).await?;
        }
        return Ok(Outcome::Null);
    }
    let take = if newest { ops.len().min(window) } else { take_count(&ops, window) };
    let more = if newest {
        // Exchange's first walk fills the window before it looks for more, so a page that ends exactly at the window
        // reports MoreAvailable and the folder answers the following request with an empty body.
        (want && ops.len() > take) || (want && walk.fts && take == window && take > 0) || (want && remaining == 0)
    } else {
        (want && ops.len() > take) || (want && remaining == 0)
    };
    let mut cur_page = (fts, snapshot, until);
    let new_modseq = if !want || remaining == 0 {
        base
    } else if newest {
        if take >= ops.len() {
            // The batch is complete: the watermark is its snapshot, so mail that arrived while it was walked is
            // delivered by the next sync (for the first walk, the snapshot taken when it started).
            cur_page = (None, None, None);
            fts.or(snapshot).unwrap_or(now_modseq)
        } else {
            cur_page = (fts, snapshot, Some(ops[take - 1].received_at));
            base
        }
    } else if ops.len() > take {
        ops[take - 1].modseq
    } else {
        now_modseq
    };

    let mut commands = Element::new(a::COMMANDS);
    for op in ops.into_iter().take(take) {
        match op.kind {
            OpKind::Add(item) => {
                let (n, sid) = ctx.dev.server_id(short, folder.id, item.id, ctx.version).await?;
                // `own_modseq` marks the version the client now has: a page of the same batch re-reads the change
                // lists from its base and must not send this item again.
                ctx.dev.set_item_state(short, item.id, Some(new_key), None, Some(item.modseq)).await?;
                let data = item_data(ctx, class, &item, &opts, short, n, true).await;
                commands.push(
                    Element::new(a::ADD)
                        .with(Element::text(a::SERVER_ID, sid))
                        .with(data),
                );
            }
            OpKind::Change(item, n) => {
                // Every change but a read-flag-only one carries
                // the full schema conversion, not just the properties a client can modify.
                let data = item_data(ctx, class, &item, &opts, short, n, true).await;
                let row = ctx.dev.item_row(short, item.id).await?;
                ctx.dev
                    .set_item_state(short, item.id, row.as_ref().and_then(|r| r.known_at), row.as_ref().and_then(|r| r.gone_at), Some(item.modseq))
                    .await?;
                let sid = row.as_ref().map_or_else(|| format!("{short}:{n}"), |r| r.server_id(ctx.aid(), short, folder.id, ctx.version));
                commands.push(Element::new(a::CHANGE).with(Element::text(a::SERVER_ID, sid)).with(data));
            }
            OpKind::Delete(item_id, n) => {
                let row = ctx.dev.item_row(short, item_id).await?;
                let sid = row.as_ref().map_or_else(|| format!("{short}:{n}"), |r| r.server_id(ctx.aid(), short, folder.id, ctx.version));
                ctx.dev.set_item_state(short, item_id, row.and_then(|r| r.known_at), Some(new_key), None).await?;
                commands.push(Element::new(a::DELETE).with(Element::text(a::SERVER_ID, sid)));
            }
        }
    }

    let prev = if recovery {
        coll.prev_key.zip(coll.prev_modseq).map(|(k, m)| (k, coll.prev_wire().unwrap_or(k), m))
    } else {
        Some((coll.sync_key, coll.wire(), coll.modseq))
    };
    ctx.dev.set_collection(short, (new_key, new_wire), new_modseq, prev).await?;
    ctx.dev.set_collection_page(short, cur_page, prev_page).await?;

    let used = commands.children.len();
    let mut el = collection_response(ctx, short, Some(new_wire), 1);
    if more {
        // MoreAvailable sits right after Status.
        el.push(Element::new(a::MORE_AVAILABLE));
    }
    if !responses.children.is_empty() {
        el.push(responses);
    }
    if !commands.children.is_empty() {
        el.push(commands);
    }
    Ok(Outcome::Collection(el, used))
}

/// The `RI` (RecipientInfoCache) collection: it advertises no entries here, but keeps the sync-key handshake.
async fn recipient_info_collection(ctx: &Ctx, c: &CollReq) -> Result<Outcome, Fail> {
    let short = c.id.as_str();
    let Some(client_key) = c.key else {
        return Ok(Outcome::Collection(collection_response(ctx, short, Some(0), 3), 0));
    };
    let coll = ctx.dev.ensure_collection(short).await?;
    let new_key = coll.sync_key.max(coll.prev_key.unwrap_or(0)) + 1;
    let new_wire = next_key(ctx.version, new_key, coll.wire(), coll.prev_wire());
    if client_key == 0 {
        ctx.dev.reset_collection(short).await?;
        ctx.dev.set_collection(short, (new_key, new_wire), 0, None).await?;
        return Ok(Outcome::Collection(collection_response(ctx, short, Some(new_wire), 1), 0));
    }
    if client_key != coll.wire() && !(c.allow_recovery && Some(client_key) == coll.prev_wire()) {
        return Ok(Outcome::Collection(collection_response(ctx, short, Some(client_key), 3), 0));
    }
    let prev = if client_key == coll.wire() {
        Some((coll.sync_key, coll.wire(), coll.modseq))
    } else {
        coll.prev_key.zip(coll.prev_modseq).map(|(k, m)| (k, coll.prev_wire().unwrap_or(k), m))
    };
    ctx.dev.set_collection(short, (new_key, new_wire), 0, prev).await?;
    Ok(Outcome::Collection(collection_response(ctx, short, Some(new_wire), 1), 0))
}

/// ApplicationData for a stored item.
async fn item_data(ctx: &Ctx, class: Class, item: &Item, opts: &Options, short: &str, n: i64, full: bool) -> Element {
    match class {
        Class::Email => {
            let raw = ctx.store().item_content(item).await.unwrap_or_default();
            let names = email::directory_names(ctx, &raw).await;
            email::app_data_with_verb(item, &raw, opts, short, n, ctx.version, full, email::last_verb_of(ctx, item).await, email::flag_of(ctx, item).await, &names, Some(ctx.account.primary_address.as_str()))
        }
        other => {
            let modified = if other == Class::Notes { pim::modified_time(ctx.store(), ctx.aid(), item).await } else { item.received_at };
            pim::to_app_data_with(other, item, opts.prefs.iter().any(|p| p.typ == 2), Some(opts), ctx.version, Some((&ctx.account.display_name, &ctx.account.primary_address)), modified)
        }
    }
}

/// Resolves a ServerId (`<short>:<n>`, or the self-contained id of 16.1) to a store item of this folder.
async fn resolve_item(ctx: &Ctx, short: &str, folder: &Folder, server_id: &str) -> Result<Option<Item>, Fail> {
    let Some((item_id, _)) = ctx.dev.item_for_sid(short, server_id, ctx.version).await? else { return Ok(None) };
    match ctx.store().item(ctx.aid(), item_id).await {
        Ok(i) if i.folder_id == folder.id => Ok(Some(i)),
        Ok(_) | Err(ex_store::Error::NotFound) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Saving an item over the StorageShutoff limit throws `QuotaExceededException`; `CollectionCommand` rethrows it
/// and `AirSyncUtility` answers the whole request with HTTP 507 and `MailboxQuotaExceeded` (113).
async fn mailbox_quota(ctx: &Ctx) -> Result<(), Fail> {
    match ctx.store().check_storage_shutoff(ctx.aid()).await {
        Err(ex_store::Error::QuotaExceeded(_)) => Err(Fail::new(StatusCode::INSUFFICIENT_STORAGE, 113)),
        Err(e) => Err(e.into()),
        Ok(()) => Ok(()),
    }
}

/// The answer to a client command a device in quarantine may not run (nothing is changed, read or sent); `None`: it runs.
// Every command but Fetch is Status 6
// (`BlockClientCommandOnQuarantine` is on: ActiveSync.settings.ini in Microsoft.Exchange.AirSync.Common.dll) - and
// CheckAndBlockClientFetchOnQuarantine - a Fetch of an item that is there, but is not the quarantine mail, is Status 9.
// The original lets the Fetch through while there is no quarantine mail (the device discovery period of a new device,
// which knows no item yet); here it is refused then too, since exmail has no mail when the texts for it are missing.
async fn quarantine_block(ctx: &Ctx, short: &str, folder: &Folder, cmd: &ClientCmd) -> Result<Option<Element>, Fail> {
    if !ctx.quarantined {
        return Ok(None);
    }
    let refused = |tag: ex_wbxml::Tag, server_id: &str, instance: &Option<DateTime<Utc>>| {
        let mut r = Element::new(tag).with(Element::text(a::SERVER_ID, server_id));
        if let Some(at) = instance {
            r.push(Element::text(ab::INSTANCE_ID, crate::compact_date(*at)));
        }
        r.with(Element::text(a::STATUS, 6))
    };
    Ok(match cmd {
        ClientCmd::Add { client_id, .. } => Some(Element::new(a::ADD).with(Element::text(a::CLIENT_ID, client_id)).with(Element::text(a::STATUS, 6))),
        ClientCmd::Change { server_id, instance, .. } => Some(refused(a::CHANGE, server_id, instance)),
        ClientCmd::Delete { server_id, instance } => Some(refused(a::DELETE, server_id, instance)),
        ClientCmd::Fetch { server_id } => match resolve_item(ctx, short, folder, server_id).await? {
            Some(item) if ctx.dev.abq_item().await? != Some(item.id) => {
                Some(Element::new(a::FETCH).with(Element::text(a::SERVER_ID, server_id)).with(Element::text(a::STATUS, 9)))
            }
            _ => None,
        },
    })
}

#[allow(clippy::too_many_arguments)]
async fn apply_command(
    ctx: &Ctx,
    c: &CollReq,
    folder: &Folder,
    class: Class,
    client_key: i64,
    opts: &Options,
    cmd: &ClientCmd,
    responses: &mut Element,
    deleted: &mut Vec<String>,
) -> Result<(), Fail> {
    let short = c.id.as_str();
    let account = ctx.aid();
    if let Some(refusal) = quarantine_block(ctx, short, folder, cmd).await? {
        responses.push(refusal);
        return Ok(());
    }
    match cmd {
        ClientCmd::Add { client_id, data } => {
            let mut resp = Element::new(a::ADD).with(Element::text(a::CLIENT_ID, client_id));
            if class == Class::Email {
                // The Email schema has no writable Add converter - the item-level conversion error is 6.
                resp.push(Element::text(a::STATUS, 6));
                responses.push(resp);
                return Ok(());
            }
            if !pim::client_data_valid(class, ctx.version, data, true) {
                // The AirSync property classes refuse the value (ConversionException) - Status 6.
                resp.push(Element::text(a::STATUS, 6));
                responses.push(resp);
                return Ok(());
            }
            if let Some((item_id, n)) = ctx.dev.item_for_client_id(short, client_id).await? {
                // Replay of an Add we already applied.
                let sid = ctx.dev.item_row(short, item_id).await?.map_or_else(|| format!("{short}:{n}"), |r| r.server_id(account, short, folder.id, ctx.version));
                resp.push(Element::text(a::SERVER_ID, sid));
                resp.push(Element::text(a::STATUS, 1));
                responses.push(resp);
                return Ok(());
            }
            mailbox_quota(ctx).await?;
            let mut new = pim::new_item(class, data);
            let mut att_added = Vec::new();
            if class == Class::Calendar && ctx.version >= 160 {
                match calatt::apply_to_props(&new.props, data, None) {
                    Ok((props, added)) => {
                        new.props = props;
                        att_added = added;
                    }
                    Err(status) => {
                        resp.push(Element::text(a::STATUS, status));
                        responses.push(resp);
                        return Ok(());
                    }
                }
            }
            let outbox = if class == Class::Calendar { occurrence::organizer_create(ctx, &mut new).await? } else { None };
            match ctx.store().create_item(account, folder.id, new).await {
                Ok(item) => {
                    if let Some(out) = outbox {
                        occurrence::send_out(ctx, out).await;
                    }
                    let (_, sid) = ctx.dev.server_id(short, folder.id, item.id, ctx.version).await?;
                    ctx.dev.set_item_client_id(short, item.id, client_id).await?;
                    ctx.dev.set_item_state(short, item.id, Some(client_key), None, Some(item.modseq)).await?;
                    resp.push(Element::text(a::SERVER_ID, sid));
                    resp.push(Element::text(a::STATUS, 1));
                    // Exchange (lab): from 16.0 the answer to a calendar Add carries the UID the server assigned; then the
                    // FileReference of each attachment the client added (EntitySyncCollection.AddExtraNodes).
                    if class == Class::Calendar && ctx.version >= 160 {
                        let mut app = Element::new(a::APPLICATION_DATA);
                        if let Some(uid) = item.props.get("uid").and_then(|v| v.as_str()) {
                            app.push(Element::text(ex_wbxml::tags::calendar::UID, uid));
                        }
                        if let Some(atts) = calatt::response_element(&att_added, &calatt::event_id(item.id, None)) {
                            app.push(atts);
                        }
                        if !app.children.is_empty() {
                            resp.push(app);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Sync Add failed");
                    resp.push(Element::text(a::STATUS, 5));
                }
            }
            responses.push(resp);
        }
        ClientCmd::Change { server_id, data, instance } => {
            // Deleting and changing the same item in one request: the deletion is applied, the change is not answered.
            if deleted.iter().any(|s| s == server_id) {
                return Ok(());
            }
            let Some(item) = resolve_item(ctx, short, folder, server_id).await? else {
                responses.push(Element::new(a::CHANGE).with(Element::text(a::SERVER_ID, server_id)).with(Element::text(a::STATUS, 8)));
                return Ok(());
            };
            if class == Class::Email
                && let Some(status) = email::change_error(data, ctx.version, item.flags.contains(Flags::DRAFT))
            {
                responses.push(Element::new(a::CHANGE).with(Element::text(a::SERVER_ID, server_id)).with(Element::text(a::STATUS, status)));
                return Ok(());
            }
            if class != Class::Email && !pim::client_data_valid(class, ctx.version, data, false) {
                responses.push(Element::new(a::CHANGE).with(Element::text(a::SERVER_ID, server_id)).with(Element::text(a::STATUS, 6)));
                return Ok(());
            }
            let mut att_added: Vec<(String, String)> = Vec::new();
            let mut att_event = calatt::event_id(item.id, None);
            let updated = if let (Some(at), Class::Calendar) = (*instance, class) {
                match occurrence::change(ctx, &item, at, data).await? {
                    Ok((updated, added, original)) => {
                        att_added = added;
                        att_event = calatt::event_id(item.id, Some(original));
                        updated
                    }
                    // A Delete of an attachment that is gone is dropped without an answer (calatt::SKIP).
                    Err(calatt::SKIP) => return Ok(()),
                    Err(status) => {
                        responses.push(Element::new(a::CHANGE).with(Element::text(a::SERVER_ID, server_id)).with(Element::text(a::STATUS, status)));
                        return Ok(());
                    }
                }
            } else if class == Class::Email {
                let (flags, cats, mut props, follow) = email::apply_change(&item, data);
                // From 16.0 a draft's subject is writable (XsoEmailSubjectProperty ReadOnlyForNonDraft).
                let subject = data
                    .text_of(em::SUBJECT)
                    .filter(|_| ctx.version >= 160 && item.flags.contains(Flags::DRAFT))
                    .map(str::to_owned);
                let mut updated = ctx.store().set_flags(account, item.id, flags, cats.as_deref()).await?;
                if subject.is_some() || props.is_some() {
                    let subject = subject.as_deref().unwrap_or(&item.subject);
                    let props = props.take().unwrap_or_else(|| updated.props.clone());
                    updated = ctx.store().update_props(account, item.id, subject, &props).await?;
                }
                // The flag's dates (`Item.SetFlag(start, due)`, `Item.CompleteFlag(completeTime)`).
                if let Some(f) = follow {
                    updated = ctx.store().set_follow_up(account, item.id, f).await?;
                }
                updated
            } else {
                // What the client left out is reset, except what its
                // `Supported` list (sync key 0) does not name.
                let supported: Option<Vec<String>> = ctx.dev.collection(short).await?.and_then(|r| r.supported).and_then(|s| serde_json::from_str(&s).ok());
                let ghosted;
                let data = if instance.is_none() {
                    ghosted = crate::ghost::fill_absent(class, ctx.version, data, supported.as_deref());
                    &ghosted
                } else {
                    data
                };
                let (subject, mut props) = pim::from_app_data(class, data, Some(&item.props));
                // The client's attachment Add / Delete (16.0 and later).
                if class == Class::Calendar && ctx.version >= 160 {
                    match calatt::apply_to_props(&props, data, Some(&calatt::event_id(item.id, None))) {
                        Ok((p, added)) => {
                            props = p;
                            att_added = added;
                        }
                        // A Delete of an attachment that is gone is dropped without an answer (calatt::SKIP).
                        Err(calatt::SKIP) => return Ok(()),
                        Err(status) => {
                            responses.push(Element::new(a::CHANGE).with(Element::text(a::SERVER_ID, server_id)).with(Element::text(a::STATUS, status)));
                            return Ok(());
                        }
                    }
                }
                // The size is the
                // stored message size (`PidTagMessageSize`, `ex_store::msgsize`) of the property item before and after the change.
                if ex_store::msgsize::props_base(&subject, &props) > ex_store::msgsize::props_base(&item.subject, &item.props) {
                    mailbox_quota(ctx).await?;
                }
                let mut meeting_out = None;
                if class == Class::Calendar {
                    let old = occurrence::calendar_of(ctx, &item).await;
                    if let Some((c, out)) = occurrence::organizer_update(ctx, &old, ex_pim::CalendarItem::from_props(&props)).await? {
                        props = c.to_props();
                        meeting_out = Some(out);
                    }
                }
                let mut updated = ctx.store().update_props(account, item.id, &subject, &props).await?;
                if let Some(out) = meeting_out {
                    occurrence::send_out(ctx, out).await;
                }
                // Categories live in the item's keywords too (EWS and IMAP read them from there).
                let cats = pim::categories(class, &props);
                let mut keywords: Vec<String> = item.keywords.iter().filter(|k| k.starts_with(['$', '\\'])).cloned().collect();
                keywords.extend(cats);
                if keywords != item.keywords {
                    updated = ctx.store().set_flags(account, item.id, updated.flags, Some(&keywords)).await?;
                }
                updated
            };
            let row = ctx.dev.item_row(short, item.id).await?;
            ctx.dev
                .set_item_state(short, item.id, row.as_ref().and_then(|r| r.known_at), row.as_ref().and_then(|r| r.gone_at), Some(updated.modseq))
                .await?;
            // The answer to a Change that added attachments names their FileReference.
            if let Some(atts) = calatt::response_element(&att_added, &att_event) {
                let mut resp = Element::new(a::CHANGE).with(Element::text(a::SERVER_ID, server_id));
                if let Some(at) = instance {
                    resp.push(Element::text(ab::INSTANCE_ID, crate::compact_date(*at)));
                }
                resp.push(Element::text(a::STATUS, 1));
                resp.push(Element::new(a::APPLICATION_DATA).with(atts));
                responses.push(resp);
            }
        }
        ClientCmd::Delete { server_id, instance } => {
            deleted.push(server_id.clone());
            let Some(item) = resolve_item(ctx, short, folder, server_id).await? else {
                responses.push(Element::new(a::DELETE).with(Element::text(a::SERVER_ID, server_id)).with(Element::text(a::STATUS, 8)));
                return Ok(());
            };
            if let (Some(at), Class::Calendar) = (*instance, class) {
                // One occurrence goes; the series stays and the client already knows its new state.
                match occurrence::delete(ctx, &item, at).await? {
                    Ok(updated) => {
                        let row = ctx.dev.item_row(short, item.id).await?;
                        ctx.dev
                            .set_item_state(short, item.id, row.as_ref().and_then(|r| r.known_at), row.as_ref().and_then(|r| r.gone_at), Some(updated.modseq))
                            .await?;
                    }
                    Err(status) => {
                        responses.push(Element::new(a::DELETE).with(Element::text(a::SERVER_ID, server_id)).with(Element::text(a::STATUS, status)));
                    }
                }
                return Ok(());
            }
            if class == Class::Calendar {
                occurrence::organizer_delete(ctx, &item).await?;
            }
            let in_deleted = folder.role() == Some(FolderRole::DeletedItems);
            if c.deletes_as_moves && class == Class::Email && !in_deleted {
                match ctx.store().folder_by_role(account, FolderRole::DeletedItems).await {
                    Ok(dest) => {
                        ctx.store().move_item(account, item.id, dest.id).await?;
                    }
                    Err(_) => ctx.store().delete_item(account, item.id).await?,
                }
            } else {
                ctx.store().delete_item(account, item.id).await?;
            }
            // The client already removed it: it must not hear about this deletion again.
            let row = ctx.dev.item_row(short, item.id).await?;
            let known_at = row.and_then(|r| r.known_at);
            ctx.dev.set_item_state(short, item.id, known_at, Some(client_key), None).await?;
        }
        ClientCmd::Fetch { server_id } => {
            let mut resp = Element::new(a::FETCH).with(Element::text(a::SERVER_ID, server_id));
            match resolve_item(ctx, short, folder, server_id).await? {
                Some(item) => {
                    let n = ctx.dev.ensure_n(short, item.id, ctx.version).await?;
                    resp.push(Element::text(a::STATUS, 1));
                    resp.push(item_data(ctx, class, &item, opts, short, n, true).await);
                }
                None => resp.push(Element::text(a::STATUS, 8)),
            }
            responses.push(resp);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------- GetItemEstimate

/// The reply to a request that fails validation: `Response/Status` 2 before 14.0, 103 from 14.0.
fn gie_invalid(version: u16) -> Reply {
    let status = if version < 140 { 2 } else { 103 };
    Reply::Xml(Element::new(ge::GET_ITEM_ESTIMATE).with(Element::new(ge::RESPONSE).with(Element::text(ge::STATUS, status))))
}

pub async fn get_item_estimate(ctx: &Ctx, body: Option<Element>) -> Res {
    let root = match take_root(body, ge::GET_ITEM_ESTIMATE, || gie_invalid(ctx.version)) {
        Ok(r) => r,
        Err(res) => return res,
    };
    let Some(colls) = root.find(ge::COLLECTIONS).filter(|c| c.find(ge::COLLECTION).is_some()) else {
        return Ok(gie_invalid(ctx.version));
    };
    let mut out = Element::new(ge::GET_ITEM_ESTIMATE);
    for c in colls.find_all(ge::COLLECTION) {
        let Some(id) = c.text_of(ge::COLLECTION_ID).filter(|i| !i.is_empty()) else {
            return Ok(gie_invalid(ctx.version));
        };
        // airsync Options/FilterType is an unsigned byte of 0..=8.
        if c.find_all(a::OPTIONS).any(|o| o.find(a::FILTER_TYPE).is_some_and(|f| !f.as_i64().is_some_and(|v| (0..=8).contains(&v)))) {
            return Ok(gie_invalid(ctx.version));
        }
        // The SyncKey lives on the AirSync page in this request.
        let Some(key_text) = c.text_of(a::SYNC_KEY) else {
            return Ok(gie_invalid(ctx.version));
        };
        // Before 14.0 the collection names its class (the 12.x request schema).
        if ctx.version < 140 && !c.text_of(ge::CLASS).is_some_and(|k| matches!(k, "Email" | "Calendar" | "Contacts" | "Tasks" | "Notes")) {
            return Ok(gie_invalid(ctx.version));
        }
        let key = parse_folder_key(key_text);
        // Errors carry the collection id and no estimate.
        let fail = |status: i64| {
            Element::new(ge::RESPONSE)
                .with(Element::text(ge::STATUS, status))
                .with(Element::new(ge::COLLECTION).with(Element::text(ge::COLLECTION_ID, id)))
        };
        // A key that is not a number
        // is InvalidSyncKey; key 0 means the sync state is not primed; an unknown folder or key is 2 / 4.
        let Some((key, allow_recovery)) = key else {
            out.push(fail(4));
            continue;
        };
        if key == 0 {
            out.push(fail(3));
            continue;
        }
        let Some(folder) = folders::resolve(ctx, id).await? else {
            out.push(fail(2));
            continue;
        };
        let class = Class::of(&folder);
        let drafts_before_16 = folder.role() == Some(FolderRole::Drafts) && ctx.version < 160;
        // Not reached for drafts before 16.0 (ignored as empty).
        if ctx.version >= 140 && !drafts_before_16 && options_rejected(ctx.version, &folder, class, c.find_all(a::OPTIONS).map(|o| o.text_of(a::CLASS))) {
            return Ok(Reply::Xml(Element::new(ge::GET_ITEM_ESTIMATE).with(Element::text(ge::STATUS, 4))));
        }
        let Some(cr) = ctx.dev.collection(id).await? else {
            out.push(fail(4));
            continue;
        };
        let (base, ck) = if key == cr.wire() {
            (cr.modseq, cr.sync_key)
        } else if allow_recovery && Some(key) == cr.prev_wire() {
            (cr.prev_modseq.unwrap_or(0), cr.prev_key.unwrap_or(0))
        } else if drafts_before_16 {
            (0, key)
        } else {
            out.push(fail(4));
            continue;
        };
        let estimate = if drafts_before_16 {
            0
        } else {
            let opts = c
                .find(a::OPTIONS)
                .map(Options::parse)
                .or_else(|| cr.options.as_deref().and_then(|o| serde_json::from_str(o).ok()))
                .unwrap_or_default();
            let newest = class == Class::Email && folder.role() != Some(FolderRole::DeletedItems);
            compute_ops(ctx, id, &folder, class, base, ck, &opts, usize::MAX, Walk { newest, fts: false, snapshot: None, until: None })
                .await?
                .0
                .len()
        };
        out.push(
            Element::new(ge::RESPONSE).with(Element::text(ge::STATUS, 1)).with(
                Element::new(ge::COLLECTION).with(Element::text(ge::COLLECTION_ID, id)).with(Element::text(ge::ESTIMATE, estimate)),
            ),
        );
    }
    Ok(Reply::Xml(out))
}

// ---------------------------------------------------------------------- Ping

fn ping_reply(status: i64, hbi: Option<i64>, max_folders: Option<usize>, folders: &[String]) -> Reply {
    let mut r = Element::new(pg::PING).with(Element::text(pg::STATUS, status));
    if let Some(h) = hbi {
        r.push(Element::text(pg::HEARTBEAT_INTERVAL, h));
    }
    if let Some(m) = max_folders {
        r.push(Element::text(pg::MAX_FOLDERS, m));
    }
    if !folders.is_empty() {
        r.push(Element::new(pg::FOLDERS).with_all(folders.iter().map(|f| Element::text(pg::FOLDER, f))));
    }
    Reply::Xml(r)
}

/// The `Ping` request, parsed with Exchange's strictness.
struct PingRequest {
    hbi: Option<i64>,
    folders: Option<Vec<String>>,
}

/// `Err(reply)` is the status-only reply Exchange sends for a malformed request.
fn parse_ping(root: &Element) -> Result<PingRequest, Reply> {
    let status = |n: i64| ping_reply(n, None, None, &[]);
    if root.children.is_empty() {
        return Err(status(4));
    }
    let mut req = PingRequest { hbi: None, folders: None };
    for child in &root.children {
        match child.tag {
            t if t == pg::HEARTBEAT_INTERVAL => {
                let Some(h) = child.as_i64() else { return Err(status(4)) };
                if !(MIN_HBI..=MAX_HBI).contains(&h) {
                    return Err(ping_reply(5, Some(h.clamp(MIN_HBI, MAX_HBI)), None, &[]));
                }
                req.hbi = Some(h);
            }
            t if t == pg::FOLDERS => {
                if child.children.len() >= MAX_FOLDERS {
                    return Err(ping_reply(6, None, Some(MAX_FOLDERS), &[]));
                }
                if child.children.is_empty() {
                    return Err(status(4));
                }
                let mut ids: Vec<String> = Vec::new();
                for f in &child.children {
                    if f.tag != pg::FOLDER {
                        return Err(status(4));
                    }
                    let (mut id, mut class) = (None, None);
                    for part in &f.children {
                        match part.tag {
                            t if t == pg::ID => id = part.as_str(),
                            t if t == pg::CLASS => class = part.as_str(),
                            _ => return Err(status(4)),
                        }
                    }
                    match (id, class) {
                        (Some(id), Some(_)) if !id.is_empty() => {
                            if ids.iter().any(|i| i == id) {
                                return Err(status(4));
                            }
                            ids.push(id.to_owned());
                        }
                        _ => return Err(status(4)),
                    }
                }
                req.folders = Some(ids);
            }
            _ => return Err(status(4)),
        }
    }
    Ok(req)
}

pub async fn ping(ctx: &Ctx, body: Option<Element>) -> Res {
    let dev = ctx.dev.device().await?;
    let saved_folders: Option<Vec<String>> = dev.ping_folders.as_deref().and_then(|f| serde_json::from_str(f).ok());
    let (hbi, ids): (i64, Vec<String>) = match body {
        None => match (dev.ping_hbi, saved_folders) {
            (Some(h), Some(f)) => (h, f),
            _ => return Ok(ping_reply(3, None, None, &[])),
        },
        Some(root) => {
            if root.tag != pg::PING {
                return Ok(ping_reply(4, None, None, &[]));
            }
            let req = match parse_ping(&root) {
                Ok(r) => r,
                Err(reply) => return Ok(reply),
            };
            let (Some(hbi), Some(ids)) = (req.hbi.or(dev.ping_hbi), req.folders.or(saved_folders)) else {
                return Ok(ping_reply(3, None, None, &[]));
            };
            if ids.is_empty() {
                return Ok(ping_reply(3, None, None, &[]));
            }
            ctx.dev.set_ping(hbi, &serde_json::to_string(&ids).unwrap_or_default()).await?;
            (hbi, ids)
        }
    };
    for id in &ids {
        if ctx.dev.folder_for_short(id).await?.is_none() {
            return Ok(ping_reply(7, None, None, &[]));
        }
    }
    match hang(ctx, "Ping", &ids, hbi as u64).await? {
        Hang::Changed(c) => Ok(ping_reply(2, None, None, &c)),
        Hang::Timeout | Hang::Stolen => Ok(ping_reply(1, None, None, &[])),
        Hang::Hierarchy => Ok(ping_reply(7, None, None, &[])),
    }
}
