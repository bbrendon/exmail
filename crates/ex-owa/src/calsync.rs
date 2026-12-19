//! `SyncCalendar` of OWA's `service.svc`: the calendar synchronisation the OWA client runs to fill its offline calendar
//! (`Microsoft.Owa.Core.Sync.js`, `SyncCalendarAction`).
//!
//!
//! The sync state is opaque to the client and keeps Exchange's layout: `v2,<ICS state>,<resumption point (4 fields)>,<old window end>`.
//! exmail's "ICS state" is the folder's change watermark (the mailbox modseq: `Store::changes`), and the resumption point of the
//! batched view query is (phase, item id, sort key).

use crate::calendar::{self, parse_in_zone};
use crate::{Req, actions::Answer, calshare_write, service};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::{DateTime, Duration, TimeZone, Utc};
use ex_store::{Account, FolderRole, Item, Tombstone};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// `SyncCalendar.MaxChangesReturnedCap`.
const MAX_CHANGES_CAP: i64 = 200;
/// `SyncCalendar.MaximumAllowedIcsBatchSize`.
const MAX_ICS_BATCH: usize = 100;
/// `SyncCalendar.IcsCutOffPercentage`.
const ICS_CUT_OFF: f64 = 0.8;
/// A sync state longer than this is not one we wrote: it is read as an empty state (client input is bounded).
const MAX_STATE_LEN: usize = 4096;
/// Ticks (100 ns) between 0001-01-01 and the Unix epoch, in seconds.
const EPOCH_SECS: i64 = 62_135_596_800;

fn ticks(t: DateTime<Utc>) -> i64 {
    (t.timestamp() + EPOCH_SECS).saturating_mul(10_000_000) + i64::from(t.timestamp_subsec_nanos() / 100)
}

fn from_ticks(n: i64) -> Option<DateTime<Utc>> {
    let secs = n.div_euclid(10_000_000) - EPOCH_SECS;
    let nanos = u32::try_from(n.rem_euclid(10_000_000) * 100).ok()?;
    Utc.timestamp_opt(secs, nanos).single()
}

/// `CalendarViewQueryResumptionPoint`: where the batched query of the calendar view goes on (single items first, then the
/// recurring masters).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Resume {
    recurring: bool,
    key: Option<i64>,
    sort: Option<i64>,
}

impl Resume {
    fn is_empty(&self) -> bool {
        self.key.is_none() && !self.recurring
    }

    fn render(&self) -> String {
        let key = self.key.map(|k| B64.encode(k.to_be_bytes())).unwrap_or_default();
        let sort = self.sort.map(|s| s.to_string()).unwrap_or_default();
        format!("1.0,{},{key},{sort}", if self.recurring { "True" } else { "False" })
    }

    fn parse(version: &str, recurring: &str, key: &str, sort: &str) -> Option<Resume> {
        if version != "1.0" {
            return None;
        }
        let recurring = match recurring.to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => return None,
        };
        let key = B64.decode(key).ok().and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok()).map(i64::from_be_bytes);
        Some(Resume { recurring, key, sort: sort.parse().ok() })
    }
}

/// `SyncCalendar.CalendarSyncState`.
#[derive(Debug, Default)]
struct SyncState {
    /// The change watermark (the mailbox modseq), when the state carries one for this folder.
    ics: Option<i64>,
    /// Whether the state carried any ICS part at all.
    has_ics: bool,
    resume: Option<Resume>,
    old_end: Option<DateTime<Utc>>,
}

impl SyncState {
    fn parse(value: &str, folder: i64) -> SyncState {
        if value.is_empty() || value.len() > MAX_STATE_LEN {
            return SyncState::default();
        }
        let p: Vec<&str> = value.split(',').collect();
        if p.len() != 7 || p[0] != "v2" {
            return SyncState::default();
        }
        let ics = B64
            .decode(p[1])
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|s| s.split_once(':').and_then(|(f, m)| Some((f.parse::<i64>().ok()?, m.parse::<i64>().ok()?))))
            .filter(|(f, _)| *f == folder)
            .map(|(_, m)| m);
        SyncState { ics, has_ics: !p[1].is_empty(), resume: Resume::parse(p[2], p[3], p[4], p[5]), old_end: p[6].parse().ok().and_then(from_ticks) }
    }

    fn is_empty(&self) -> bool {
        !self.has_ics && self.resume.is_none() && self.old_end.is_none()
    }
}

fn render_state(folder: i64, watermark: i64, resume: Option<&Resume>, old_end: Option<DateTime<Utc>>) -> String {
    let ics = B64.encode(format!("{folder}:{watermark}"));
    let resume = resume.map_or_else(|| ",,,".to_owned(), Resume::render);
    format!("v2,{ics},{resume},{}", old_end.map(|t| ticks(t).to_string()).unwrap_or_default())
}

/// One item of the calendar as the synchronisation sees it.
struct Row {
    id: String,
    change_key: String,
    uid: Option<String>,
    kind: String,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    /// The item's own time zone (the wall clock properties are expressed in it).
    zone: Option<ex_cal::Zone>,
}

fn time_of(v: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok().map(|d| d.with_timezone(&Utc))
}

impl Row {
    fn of(v: &Value) -> Option<Row> {
        let id = v.pointer("/ItemId/Id")?.as_str()?.to_owned();
        Some(Row {
            change_key: v.pointer("/ItemId/ChangeKey").and_then(Value::as_str).unwrap_or_default().to_owned(),
            uid: v["UID"].as_str().filter(|u| !u.is_empty()).map(str::to_owned),
            kind: v["CalendarItemType"].as_str().unwrap_or("Single").to_owned(),
            start: time_of(&v["Start"]),
            end: time_of(&v["End"]),
            zone: calendar::item_zone(v),
            id,
        })
    }
}

/// `SyncCalendarItemType` after `GetEwsItemId` and the date conversion: an `EwsCalendarItemType` of the response.
#[derive(Clone)]
struct Typed {
    id: String,
    change_key: String,
    uid: Option<String>,
    kind: String,
    start: Option<DateTime<Utc>>,
    start_wall: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    end_wall: Option<DateTime<Utc>>,
    zone: Option<ex_cal::Zone>,
    /// The item came from the view query (`RowData` is set): its properties are answered as read.
    row_data: bool,
}

impl Typed {
    fn of(row: &Row, row_data: bool, with_wall: bool) -> Typed {
        Typed {
            id: row.id.clone(),
            change_key: row.change_key.clone(),
            uid: row.uid.clone(),
            kind: row.kind.clone(),
            start: row.start,
            start_wall: with_wall.then_some(row.start).flatten(),
            end: row.end,
            end_wall: with_wall.then_some(row.end).flatten(),
            zone: row.zone.clone(),
            row_data,
        }
    }

    fn json(&self, req_zone: &ex_cal::Zone) -> Value {
        let mut o = Map::new();
        o.insert("ItemId".into(), json!({"__type": "ItemId:#Exchange", "Id": self.id, "ChangeKey": self.change_key}));
        if let Some(u) = &self.uid {
            o.insert("UID".into(), json!(u));
        }
        o.insert("CalendarItemType".into(), json!(self.kind));
        let own = self.zone.clone().unwrap_or_else(ex_cal::Zone::utc);
        for (name, t, wall) in [("Start", self.start, false), ("StartWallClock", self.start_wall, true), ("End", self.end, false), ("EndWallClock", self.end_wall, true)] {
            if let Some(t) = t {
                o.insert(name.into(), json!(calendar::iso_string(if wall { &own } else { req_zone }, t)));
            }
        }
        Value::Object(o)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Updated,
    WithInstances,
    WithoutInstances,
    Unchanged,
}

/// The lists of the response and `syncItemsHashSet`.
#[derive(Default)]
struct Acc {
    seen: HashSet<String>,
    updated: Vec<Typed>,
    with_instances: Vec<Typed>,
    without_instances: Vec<Typed>,
    unchanged: Vec<Typed>,
    deleted: Vec<(String, String)>,
    include_additional: bool,
}

impl Acc {
    // Returns how many items the batch grew by.
    fn add(&mut self, mut t: Typed, target: Target) -> usize {
        if self.seen.contains(&t.id) {
            return 0;
        }
        if t.kind != "Occurrence" && !t.row_data {
            t.start_wall = None;
            t.end_wall = None;
            if !self.include_additional {
                if t.kind != "RecurringMaster" {
                    t.uid = None;
                }
                t.start = None;
                t.end = None;
            }
        }
        if target == Target::Unchanged {
            self.unchanged.push(t);
            return 1;
        }
        self.seen.insert(t.id.clone());
        let was_unchanged = self.unchanged.iter().position(|u| u.id == t.id).map(|i| self.unchanged.remove(i)).is_some();
        match target {
            Target::Updated => self.updated.push(t),
            Target::WithInstances => self.with_instances.push(t),
            _ => self.without_instances.push(t),
        }
        usize::from(!was_unchanged)
    }

    fn add_deleted(&mut self, id: String, change_key: String) -> usize {
        if self.seen.insert(id.clone()) {
            self.deleted.push((id, change_key));
            1
        } else {
            0
        }
    }
}

fn fault_null() -> Answer {
    Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object.")
}

fn arg(msg: String) -> Answer {
    Answer::FaultOwned("ArgumentException", msg)
}

/// `ExDateTime.Parse(string)` of a window bound.
fn window_bound(q: &Value, name: &str, zone: &ex_cal::Zone) -> Result<DateTime<Utc>, Answer> {
    let Some(s) = q[name].as_str() else { return Err(Answer::Fault("ArgumentNullException", "Value cannot be null.\r\nParameter name: s")) };
    parse_in_zone(zone, s).ok_or(Answer::Fault("FormatException", "String was not recognized as a valid DateTime."))
}

/// The calendar folder of a `TargetFolderId` (`IdConverter.ConvertFolderIdToIdAndSessionReadOnly`).
async fn folder_of(r: &Req, acct: &Account, id: &Value) -> Result<ex_store::Folder, Answer> {
    let base = id.get("BaseFolderId").filter(|b| b.is_object()).unwrap_or(id);
    let distinguished = base["__type"].as_str().is_some_and(|t| t.starts_with("DistinguishedFolderId"));
    let ews = match (distinguished, base["Id"].as_str()) {
        (true, Some(name)) => match FolderRole::parse(name) {
            Some(role) => r.state.store.folder_by_role(acct.id, role).await.ok().map(|f| ex_ews::EwsIds::new(acct).folder(f.id)),
            None => None,
        },
        (false, Some(s)) if !s.is_empty() => Some(s.to_owned()),
        _ => None,
    };
    let Some(ews) = ews else { return Err(Answer::Fault("ErrorInvalidIdMalformedException", "Id must be non-empty.")) };
    match calshare_write::calendar(r, acct, &ews).await {
        Some((f, _)) => Ok(f),
        None => Err(Answer::Fault("ObjectNotFoundException", "The specified object was not found in the store.")),
    }
}

/// A FindItem of the folder over the EWS operation (the calendar view of a window, or every stored item).
async fn find(r: &Req, acct: &Account, req: &Value, folder: &str, window: Option<(DateTime<Utc>, DateTime<Utc>)>) -> Result<Vec<Row>, Answer> {
    let stamp = |t: DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let props = ["UID", "CalendarItemType", "Start", "End", "StartTimeZone", "ItemClass"];
    let mut body = json!({
        "ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": props.iter().map(|p| json!({"__type": "PropertyUri:#Exchange", "FieldURI": p})).collect::<Vec<_>>()},
        "Traversal": "Shallow", "ParentFolderIds": [{"__type": "FolderId:#Exchange", "Id": folder}]});
    if let Some((a, b)) = window {
        body["CalendarView"] = json!({"StartDate": stamp(a), "EndDate": stamp(b)});
    }
    let header = req.get("Header").cloned().unwrap_or_else(|| json!({"RequestServerVersion": "Exchange2013"}));
    let v = Box::pin(service::run_ews(&r.state, acct, "FindItem", &json!({"Header": header, "Body": body})))
        .await
        .map_err(|(code, message)| Answer::FaultOwned("ServiceResponseException", format!("{code}: {message}")))?;
    let m = v.pointer("/Body/ResponseMessages/Items/0").cloned().unwrap_or(Value::Null);
    if m["ResponseClass"] != "Success" {
        return Err(Answer::FaultOwned("ServiceResponseException", m["ResponseCode"].as_str().unwrap_or("ErrorInternalServerError").to_owned()));
    }
    Ok(m.pointer("/RootFolder/Items").and_then(Value::as_array).map(|a| a.iter().filter_map(Row::of).collect()).unwrap_or_default())
}

/// `ItemId` of an item the store removed: the id EWS answered for it (its generation rides in the id), with the change key of the
/// removal.
fn removed_id(acct: &Account, t: &Tombstone) -> (String, String) {
    let ids = ex_ews::EwsIds::new(acct);
    let stub = Item {
        id: t.item_id,
        account_id: acct.id,
        folder_id: t.folder_id,
        uid: t.uid,
        item_class: String::new(),
        subject: String::new(),
        from_addr: String::new(),
        to_addrs: String::new(),
        message_id: None,
        sent_at: None,
        received_at: t.received_at,
        size: 0,
        flags: ex_store::Flags(0),
        keywords: Vec::new(),
        blob: None,
        props: Value::Null,
        modseq: t.modseq,
        created_modseq: t.created_modseq,
        conv_id: None,
        conv_index: None,
    };
    (ids.item_of(&stub), ids.item_change_key(t.modseq))
}

fn is_calendar_class(class: &str) -> bool {
    class.len() >= 15 && class[..15].eq_ignore_ascii_case("IPM.Appointment")
}

/// `SyncCalendar`: the changes of one calendar folder inside a time window since the last sync state.
pub async fn sync_calendar(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(sync_calendar_inner(r, acct, req)).await
}

#[allow(clippy::too_many_lines)]
async fn sync_calendar_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    // `SyncCalendarRequestWrapper.Request`: a missing `request` is a null reference.
    let Some(q) = req.get("request").filter(|q| q.is_object()) else { return fault_null() };
    let zone = calendar::request_zone(req);
    // The constructor: the bounds are parsed first.
    let window_start = match window_bound(q, "WindowStart", &zone) {
        Ok(t) => t,
        Err(a) => return a,
    };
    let window_end = match window_bound(q, "WindowEnd", &zone) {
        Ok(t) => t,
        Err(a) => return a,
    };
    let requested = q["MaxChangesReturned"].as_i64().unwrap_or(0);
    let max_changes = if requested == 0 || requested > MAX_CHANGES_CAP { MAX_CHANGES_CAP } else { requested };
    let include_additional = q["RespondWithAdditionalData"].as_bool().unwrap_or(false);
    // `InternalExecute`: the folder, then the inner command's argument checks.
    let Some(folder_id) = q.get("FolderId").filter(|f| f.is_object()) else { return fault_null() };
    let folder = match folder_of(r, acct, folder_id).await {
        Ok(f) => f,
        Err(a) => return a,
    };
    if window_end < window_start {
        return arg("Window end time must be greater than start time".into());
    }
    if window_start + Duration::days(36525) < window_end {
        let span = window_end - window_start;
        return arg(format!("Window time range is too large: {}.{:02}:{:02}:{:02}", span.num_days(), span.num_hours() % 24, span.num_minutes() % 60, span.num_seconds() % 60));
    }
    if max_changes < 0 {
        return arg(format!("maxChangesReturned < 0: {max_changes}"));
    }
    let max_changes = max_changes as usize;

    let state = SyncState::parse(q["SyncState"].as_str().unwrap_or_default(), folder.id);
    let store = &r.state.store;
    // The watermark first: a change made while the items are read is then seen again by the next sync, never lost.
    let Ok(current_modseq) = store.modseq(acct.id).await else { return Answer::Fault("StoragePermanentException", "The mailbox could not be read.") };
    // An empty state, one without the old window end or a window that starts after it asks ICS for a catch-up state and
    // queries the whole window again.
    let catch_up = state.is_empty() || state.old_end.is_none_or(|e| window_start >= e) || state.ics.is_none();
    let (watermark, query_start) = if catch_up { (current_modseq, window_start) } else { (state.ics.unwrap_or(current_modseq), state.old_end.unwrap_or(window_start)) };

    let ews_folder = ex_ews::EwsIds::new(acct).folder(folder.id);
    let rows = match find(r, acct, req, &ews_folder, None).await {
        Ok(v) => v,
        Err(a) => return a,
    };
    let view = match find(r, acct, req, &ews_folder, Some((window_start, window_end))).await {
        Ok(v) => v,
        Err(a) => return a,
    };
    let by_id: HashMap<&str, &Row> = rows.iter().map(|x| (x.id.as_str(), x)).collect();
    // The occurrences and exceptions the window has, by series.
    let mut occurrences: HashMap<String, Vec<&Row>> = HashMap::new();
    for o in view.iter().filter(|o| o.kind == "Occurrence" || o.kind == "Exception") {
        if let Some(master) = ex_ews::occurrence_master_id(&o.id, &acct.primary_address) {
            occurrences.entry(master).or_default().push(o);
        }
    }
    let overlaps = |row: &Row, a: DateTime<Utc>, b: DateTime<Utc>| row.start.is_some_and(|s| s < b) && row.end.or(row.start).is_some_and(|e| e > a);

    let mut acc = Acc { include_additional, ..Acc::default() };
    let mut more = true;
    let mut resume_out: Option<Resume> = None;
    let mut remaining = max_changes;

    // `DoQuerySync`.
    if window_end > query_start {
        let resuming = state.resume.clone().filter(|p| !p.is_empty());
        // The rows of the folder view: single items ordered by end time, then the recurring masters ordered by start.
        let mut singles: Vec<(i64, i64, &Row)> = Vec::new();
        let mut masters: Vec<(i64, i64, &Row)> = Vec::new();
        for row in &rows {
            let Some(store_id) = ex_ews::EwsIds::new(acct).item_store_id(&row.id) else { continue };
            if row.kind == "RecurringMaster" {
                let has = occurrences.get(&row.id).is_some_and(|o| o.iter().any(|x| overlaps(x, query_start, window_end)));
                if has {
                    masters.push((row.start.map_or(0, ticks), store_id, row));
                }
            } else if row.start.is_some() && overlaps(row, query_start, window_end) {
                singles.push((row.end.or(row.start).map_or(0, ticks), store_id, row));
            }
        }
        singles.sort_by_key(|(k, id, _)| (*k, *id));
        masters.sort_by_key(|(k, id, _)| (*k, *id));
        let phased = singles.iter().map(|x| (false, x)).chain(masters.iter().map(|x| (true, x)));
        let mut resume = Resume::default();
        let mut finished = true;
        let mut added = 0usize;
        for (recurring, (key, store_id, row)) in phased {
            if let Some(p) = &resuming {
                // The phase before the resumption point is done; inside it, rows before the point are done.
                if p.recurring && !recurring {
                    continue;
                }
                if p.recurring == recurring && p.key.is_some() && (*key, *store_id) < (p.sort.unwrap_or(i64::MIN), p.key.unwrap_or(i64::MIN)) {
                    continue;
                }
            }
            if added >= remaining {
                resume = Resume { recurring, key: Some(*store_id), sort: Some(*key) };
                finished = false;
                break;
            }
            added += 1;
            let first_window = window_start == query_start;
            if recurring {
                let before = !first_window && occurrences.get(&row.id).is_some_and(|o| o.iter().any(|x| overlaps(x, window_start, query_start)));
                acc.add(Typed::of(row, true, true), if before { Target::Unchanged } else { Target::WithInstances });
            } else if first_window || row.start.is_some_and(|s| s >= query_start) {
                acc.add(Typed::of(row, true, true), Target::Updated);
            }
        }
        remaining = remaining.saturating_sub(added);
        more = !finished;
        resume_out = Some(resume);
    }

    // `DoIcsSync`.
    let mut new_watermark = watermark;
    if remaining != 0 {
        // The changes since the watermark in the order they were made.
        let ch = match store.changes(acct.id, folder.id, watermark).await {
            Ok(c) => c,
            Err(_) => return Answer::Fault("StoragePermanentException", "The calendar folder could not be read."),
        };
        enum Ev<'a> {
            Changed(&'a Item),
            Removed(&'a Tombstone),
        }
        let mut events: Vec<(i64, Ev)> = ch.changed.iter().map(|i| (i.modseq, Ev::Changed(i))).chain(ch.removed.iter().map(|t| (t.modseq, Ev::Removed(t)))).collect();
        events.sort_by_key(|(m, _)| *m);
        let cut_off = if remaining == 1 { 1 } else { (ICS_CUT_OFF * remaining as f64) as usize };
        let ids = ex_ews::EwsIds::new(acct);
        let mut taken = 0usize;
        let mut added = 0usize;
        loop {
            let take = (cut_off - added.min(cut_off)).clamp(1, MAX_ICS_BATCH);
            let end = (taken + take).min(events.len());
            // A change batch does not stop inside the entries of one modseq: the watermark could not tell them apart.
            let mut stop = end;
            while stop > taken && stop < events.len() && events[stop].0 == events[stop - 1].0 {
                stop += 1;
            }
            for (_, ev) in &events[taken..stop] {
                match ev {
                    Ev::Removed(t) => {
                        let (id, ck) = removed_id(acct, t);
                        added += acc.add_deleted(id, ck);
                    }
                    Ev::Changed(item) if is_calendar_class(&item.item_class) => {
                        let Some(row) = by_id.get(ids.item_of(item).as_str()) else { continue };
                        if row.kind == "RecurringMaster" {
                            let occs = occurrences.get(&row.id).map(Vec::as_slice).unwrap_or_default();
                            if occs.is_empty() {
                                added += acc.add(Typed::of(row, false, true), Target::WithoutInstances);
                            } else {
                                added += acc.add(Typed::of(row, false, true), Target::WithInstances);
                                for o in occs {
                                    let mut t = Typed::of(o, false, o.kind == "Occurrence");
                                    // The wall clock of an occurrence is read in the zone of its series.
                                    t.zone = row.zone.clone().or_else(|| o.zone.clone());
                                    added += acc.add(t, Target::Updated);
                                }
                            }
                        } else if row.start.is_some_and(|s| s < window_end) && row.end.or(row.start).is_some_and(|e| e > window_start) {
                            added += acc.add(Typed::of(row, false, true), Target::Updated);
                        } else {
                            added += acc.add_deleted(row.id.clone(), row.change_key.clone());
                        }
                    }
                    Ev::Changed(_) => {}
                }
            }
            taken = stop;
            if taken >= events.len() || added >= cut_off {
                break;
            }
        }
        more = taken < events.len();
        new_watermark = if more { events.get(taken - 1).map_or(watermark, |e| e.0) } else { ch.modseq.max(watermark) };
    }

    // `AssembleResponse` and the state: the old window end is kept while more is to come, else it is the window end.
    let resume = if more { resume_out.filter(|p| !p.is_empty()) } else { None };
    let old_end = if more { state.old_end } else { Some(window_end) };
    let sync_state = render_state(folder.id, new_watermark, resume.as_ref(), old_end);
    let items = |v: &[Typed]| Value::Array(v.iter().map(|t| t.json(&zone)).collect());
    Answer::Json(json!({
        "SyncState": sync_state,
        "IncludesLastItemInRange": !more,
        "DeletedItems": acc.deleted.iter().map(|(id, ck)| json!({"__type": "ItemId:#Exchange", "Id": id, "ChangeKey": ck})).collect::<Vec<_>>(),
        "UpdatedItems": items(&acc.updated),
        "RecurrenceMastersWithInstances": items(&acc.with_instances),
        "RecurrenceMastersWithoutInstances": items(&acc.without_instances),
        "UnchangedRecurrenceMastersWithInstances": items(&acc.unchanged),
    }))
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn state_round_trips() {
        let p = Resume { recurring: true, key: Some(42), sort: Some(637_000_000_000_000_000) };
        let end = Utc.with_ymd_and_hms(2026, 12, 13, 0, 0, 0).single();
        let s = render_state(7, 99, Some(&p), end);
        let back = SyncState::parse(&s, 7);
        assert_eq!((back.ics, back.resume, back.old_end), (Some(99), Some(p), end));
        // Another folder's watermark is not ours; the empty resumption point is none.
        let other = SyncState::parse(&render_state(7, 99, None, None), 8);
        assert_eq!((other.ics, other.resume, other.old_end), (None, None, None));
    }

    #[test]
    fn bad_states_are_empty() {
        for s in ["", "v1,a,b,c,d,e,f", "v2,x", &"v2,".repeat(5000)] {
            assert!(SyncState::parse(s, 1).is_empty(), "{s}");
        }
    }
}
