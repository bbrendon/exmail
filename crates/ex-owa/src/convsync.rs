//! `SyncConversation` of OWA's `service.svc`: the conversation list synchronisation of the offline `SyncManager`
//! (`Microsoft.Owa.Core.Sync.js`, `SyncConversationAction`).
//!
//! Exchange finds the deletions in the
//! ICS manifest (`MailboxSyncProviderFactory.GenerateConversationChanges`: a `ServerManifestEntry` carries the `ConversationId` of
//! the deleted message) and answers `DeletedConversations` with the conversation and the folder. exmail's tombstones carry no
//! conversation id, so the "ICS state" field holds what the client has instead: per conversation its id, a digest of the
//! conversation as answered and its last delivery time. A conversation of that list that the folder no longer shows (moved,
//! deleted, or no longer in the sync window) is a deleted conversation, one whose digest changed or that is new in the window
//! is a changed conversation. The answer is what the ICS plus query syncs of Exchange come to.

use crate::{Req, actions::Answer, service};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use ex_store::{Account, FolderRole};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// `SyncStateVersionPrefix`.
const PREFIX: &str = "SS6";
/// `NumberOfFields` of one folder in the state.
const FIELDS: usize = 9;
/// Most conversations of one folder the sync window holds (bounds the state and the work of one call).
const MAX_WINDOW: usize = 2000;
/// Most changes one call answers whatever `MaxChangesReturned` says.
const MAX_CHANGES_CAP: usize = 1000;
/// A state longer than this is not one we wrote: read as no state (a full sync).
const MAX_STATE_LEN: usize = 1 << 20;
/// Rows of one `FindConversation` call (`FIND_LIMIT`).
const PAGE: usize = 1000;

/// One conversation the client has: `(conversation id, digest, last delivery time in seconds)`.
type Known = (String, String, i64);

/// `SyncStatePerFolder`.
struct FolderState {
    folder: String,
    sort_by: String,
    instance_key: String,
    more_items: bool,
    days: i32,
    min: i32,
    max: i32,
    need_query: bool,
    known: Vec<Known>,
    /// The folder came into being with this request (no state of the client).
    fresh: bool,
}

/// The answer of a command that failed: `SingleResponseMessage.Initialize(code, exception)`.
fn error(code: &str, text: &str) -> Answer {
    Answer::Json(json!({"Header": {"ServerVersionInfo": service::server_version_info()}, "Body": {
        "__type": "SyncConversationResponseMessage:#Exchange", "ResponseClass": "Error", "ResponseCode": code, "MessageText": text, "DescriptiveLinkKey": 0,
        "SyncState": null, "IncludesLastItemInRange": false, "Conversations": null, "DeletedConversations": null, "ConversationViewDataList": null}}))
}

fn invalid_state() -> Answer {
    error("ErrorInvalidSyncStateData", "Synchronization state data is corrupt or otherwise invalid.")
}

fn id_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=-_".contains(&b))
}

fn parse_known(s: &str) -> Option<Vec<Known>> {
    if s.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for e in s.split(';') {
        let mut p = e.split('.');
        let (id, digest, ldt) = (p.next()?, p.next()?, p.next()?);
        if p.next().is_some() || !id_ok(id) || digest.len() != 16 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        out.push((id.to_owned(), digest.to_owned(), ldt.parse().ok()?));
        if out.len() > MAX_WINDOW {
            return None;
        }
    }
    Some(out)
}

fn render_known(k: &[Known]) -> String {
    k.iter().map(|(id, d, t)| format!("{id}.{d}.{t}")).collect::<Vec<_>>().join(";")
}

/// `SplitSyncStates`: a state of another format is no state (a full sync); a malformed field is `ErrorInvalidSyncStateData`.
fn split_states(state: &str, requested: &[String], partial: bool) -> Result<Vec<FolderState>, Answer> {
    if state.is_empty() || state.len() > MAX_STATE_LEN {
        return Ok(Vec::new());
    }
    let a: Vec<&str> = state.split(',').collect();
    if a[0] != PREFIX || a.len() % FIELDS != 1 {
        return Ok(Vec::new());
    }
    let mut out: Vec<FolderState> = Vec::new();
    for c in a[1..].chunks(FIELDS) {
        if !(partial || requested.iter().any(|r| r == c[0])) {
            continue;
        }
        if out.iter().any(|s| s.folder == c[0]) {
            return Err(invalid_state());
        }
        let b = |s: &str| match s.to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        };
        let (Some(more), Some(days), Some(min), Some(max), Some(need), Some(known)) =
            (b(c[3]), c[4].parse().ok(), c[5].parse().ok(), c[6].parse().ok(), b(c[7]), parse_known(c[8]))
        else {
            return Err(invalid_state());
        };
        if !c[2].is_empty() && !c[2].bytes().all(|x| x.is_ascii_alphanumeric() || b"+/=".contains(&x)) {
            return Err(invalid_state());
        }
        out.push(FolderState { folder: c[0].to_owned(), sort_by: c[1].to_owned(), instance_key: c[2].to_owned(), more_items: more, days, min, max, need_query: need, known, fresh: false });
    }
    Ok(out)
}

/// `JoinSyncStates`.
fn join_states(s: &[FolderState]) -> String {
    let mut out = String::from(PREFIX);
    for f in s {
        out.push_str(&format!(
            ",{},{},{},{},{},{},{},{},{}",
            f.folder, f.sort_by, f.instance_key, if f.more_items { "True" } else { "False" }, f.days, f.min, f.max, if f.need_query { "True" } else { "False" }, render_known(&f.known)
        ));
    }
    out
}

fn iso(secs: i64) -> String {
    DateTime::<Utc>::from_timestamp(secs, 0).map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true)).unwrap_or_default()
}

fn digest(row: &Value) -> String {
    Sha256::digest(row.to_string().as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// `ExTraceGlobals`-free port of `ValidateAndSetSortBy`: no order, last delivery time, or last delivery-or-renew time followed
/// by last delivery time are the orders `SyncConversation` knows (exmail has no renew time: the two come to the same order).
fn sort_supported(order: &Value) -> bool {
    let Some(list) = order.as_array().filter(|l| !l.is_empty()) else { return true };
    let name = |i: usize| list[i]["Path"]["FieldURI"].as_str().unwrap_or_default().to_owned();
    match list.len() {
        1 => name(0) == "ConversationLastDeliveryTime",
        2 => name(0) == "ConversationLastDeliveryOrRenewTime" && name(1) == "ConversationLastDeliveryTime",
        _ => false,
    }
}

fn find_body(shape: &Value, shape_name: &Value, folder: &str, offset: usize, count: usize) -> Value {
    let mut body = json!({
        "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": folder}},
        "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": offset, "MaxEntriesReturned": count},
        "SortOrder": [{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationLastDeliveryTime"}}],
        "ConversationShape": shape});
    if shape_name.is_string() {
        body["ShapeName"] = shape_name.clone();
    }
    body
}

/// One `FindConversation` page of a folder: `(rows, total conversations in the view)`. `Ok(None)`: the folder is gone.
async fn page(r: &Req, acct: &Account, header: &Value, body: Value) -> Result<Option<(Vec<Value>, usize)>, Answer> {
    match Box::pin(service::run_ews(&r.state, acct, "FindConversation", &json!({"Header": header, "Body": body}))).await {
        Ok(v) => {
            let m = v.pointer("/Body/ResponseMessages/Items/0").cloned().unwrap_or_else(|| v["Body"].clone());
            let rows = m["Conversations"].as_array().cloned().unwrap_or_default();
            let total = m["TotalConversationsInView"].as_u64().unwrap_or(rows.len() as u64) as usize;
            Ok(Some((rows, total)))
        }
        Err((code, _)) if code == "ErrorFolderNotFound" || code == "ErrorInvalidFolderId" || code == "ErrorItemNotFound" => Ok(None),
        Err((code, text)) => Err(error(&code, &text)),
    }
}

/// `SyncConversation`.
pub async fn sync_conversation(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(run(r, acct, req)).await
}

#[allow(clippy::too_many_lines)]
async fn run(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(q) = req.get("Body").filter(|b| b.is_object()) else {
        return Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object.");
    };
    // `DataMember(IsRequired = true)`: `MaxChangesReturned` and `FolderIds`.
    let (Some(max_requested), Some(folder_ids)) = (q["MaxChangesReturned"].as_i64(), q["FolderIds"].as_array()) else {
        return Answer::Fault("ArgumentNullException", "Value cannot be null.");
    };
    let header = req.get("Header").cloned().unwrap_or_else(|| json!({"RequestServerVersion": "Exchange2013"}));
    // The constructor: the sort order, then (in `Execute`) the folder ids.
    if !sort_supported(&q["SortOrder"]) {
        return error("ErrorInvalidPropertyForSortBy", "Invalid property specified for sort by argument, only frequently referenced property (FieldURI) is supported.");
    }
    // `TranslateFolderIds`: a distinguished folder becomes its folder id; one that does not exist is not found.
    let mut folders: Vec<String> = Vec::new();
    for f in folder_ids {
        let distinguished = f["__type"].as_str().is_some_and(|t| t.starts_with("DistinguishedFolderId"));
        let id = match (distinguished, f["Id"].as_str()) {
            (true, Some(name)) => match FolderRole::parse(name) {
                Some(role) => match r.state.store.folder_by_role(acct.id, role).await {
                    Ok(folder) => ex_ews::EwsIds::new(acct).folder(folder.id),
                    Err(_) => return error("ErrorFolderNotFound", "The specified folder could not be found in the store."),
                },
                None => return error("ErrorFolderNotFound", "The specified folder could not be found in the store."),
            },
            (false, Some(s)) if id_ok(s) => s.to_owned(),
            _ => return error("ErrorInvalidFolderId", "The specified folder Id was invalid."),
        };
        if !folders.contains(&id) {
            folders.push(id);
        }
    }
    let partial = q["IsPartialFolderList"].as_bool().unwrap_or(false);
    let quick = q["DoQuickSync"].as_bool().unwrap_or(false);
    let mut states = match split_states(q["SyncState"].as_str().unwrap_or_default(), &folders, partial) {
        Ok(s) => s,
        Err(a) => return a,
    };
    let (days, min, max) = (q["NumberOfDays"].as_i64().unwrap_or(0) as i32, q["MinimumCount"].as_i64().unwrap_or(0) as i32, q["MaximumCount"].as_i64().unwrap_or(0) as i32);
    // `MaxChangesReturned` bounds the work: it is never a size.
    let max_changes = usize::try_from(max_requested.max(0)).unwrap_or(0).min(MAX_CHANGES_CAP);
    let window_time = if days == 0 { None } else { Some(Utc::now() - Duration::days(i64::from(days))) };
    let min_index = i64::from(min.max(0));
    let max_index = if max > 0 { i64::from(max) } else { i64::MAX };
    let shape = if q["ConversationShape"].is_object() || q["ShapeName"].is_string() {
        q["ConversationShape"].clone()
    } else {
        // `defaultSyncConversationResponseShape`.
        json!({"__type": "ConversationResponseShape:#Exchange", "BaseShape": "Default", "AdditionalProperties": [
            {"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationPreview"}, {"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationDraftItemIds"}]})
    };
    let probe_shape = json!({"__type": "ConversationResponseShape:#Exchange", "BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationLastDeliveryTime"}]});
    let shape_name = q["ShapeName"].clone();

    let mut changed_out: Vec<Value> = Vec::new();
    let mut deleted_out: Vec<Value> = Vec::new();
    let mut view_data: Vec<Value> = Vec::new();
    let mut includes_last = true;
    let mut vanished: Vec<String> = Vec::new();

    for folder in &folders {
        if changed_out.len() + deleted_out.len() >= max_changes {
            // `DoIcsSyncs` stops at `MaxChangesReturned`; the folders it has not reached keep (or get) a state.
            includes_last = false;
            if !states.iter().any(|s| &s.folder == folder) {
                states.push(FolderState { folder: folder.clone(), sort_by: String::new(), instance_key: String::new(), more_items: true, days, min, max, need_query: true, known: Vec::new(), fresh: true });
            }
            continue;
        }
        let idx = match states.iter().position(|s| &s.folder == folder) {
            Some(i) => i,
            None => {
                states.push(FolderState { folder: folder.clone(), sort_by: String::new(), instance_key: String::new(), more_items: true, days: 0, min: 0, max: 0, need_query: true, known: Vec::new(), fresh: true });
                states.len() - 1
            }
        };
        let params_changed = !quick && (states[idx].days != days || states[idx].min != min || states[idx].max != max);
        let query_mode = !quick && (states[idx].fresh || params_changed || states[idx].need_query);
        let oldest_known = states[idx].known.iter().map(|k| k.2).min();

        // The window: the folder's conversations newest first, as far as `ReadMoreRows` reads them (query sync) or as far as the
        // client's last row (ICS sync: `ShouldAddConversation`).
        let mut window: Vec<(String, i64)> = Vec::new();
        let mut total = 0usize;
        let mut more_items = false;
        let mut offset = 0usize;
        'rows: loop {
            let Some((rows, t)) = (match page(r, acct, &header, find_body(&probe_shape, &Value::Null, folder, offset, PAGE)).await {
                Ok(p) => p,
                Err(a) => return a,
            }) else {
                vanished.push(folder.clone());
                break;
            };
            total = t;
            let n = rows.len();
            for row in rows {
                let (Some(id), Some(ldt)) = (row["ConversationId"]["Id"].as_str(), row["LastDeliveryTime"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok())) else { continue };
                let ldt = ldt.with_timezone(&Utc);
                let k = window.len() as i64;
                let included = if query_mode {
                    // `ShouldStopReadingRows` with the index of the row before: the minimum count, then the day window and the maximum.
                    (k - 1) < min_index || ((k - 1) < max_index && window_time.is_none_or(|w| ldt >= w))
                } else {
                    oldest_known.is_some_and(|o| ldt.timestamp() >= o)
                };
                if !included {
                    more_items = true;
                    break 'rows;
                }
                if window.len() >= MAX_WINDOW {
                    more_items = true;
                    break 'rows;
                }
                window.push((id.to_owned(), ldt.timestamp()));
            }
            offset += n;
            if n < PAGE || offset >= total {
                break;
            }
        }
        if vanished.last() == Some(folder) {
            // `TryBindToFolder`: a folder that is gone is dropped from the state.
            states.remove(idx);
            continue;
        }
        // The rows as the client asked for them, for the window's conversations.
        let mut rows: HashMap<String, Value> = HashMap::new();
        let mut offset = 0usize;
        while offset < window.len() && !window.is_empty() {
            let want = (window.len() - offset).min(PAGE);
            match page(r, acct, &header, find_body(&shape, &shape_name, folder, offset, want)).await {
                Ok(Some((got, _))) => {
                    if got.is_empty() {
                        break;
                    }
                    offset += got.len();
                    for g in got {
                        if let Some(id) = g["ConversationId"]["Id"].as_str() {
                            rows.insert(id.to_owned(), g.clone());
                        }
                    }
                }
                Ok(None) => break,
                Err(a) => return a,
            }
        }

        let st = &mut states[idx];
        let known: HashMap<&str, &Known> = st.known.iter().map(|k| (k.0.as_str(), k)).collect();
        let in_window: HashMap<&str, i64> = window.iter().map(|(id, t)| (id.as_str(), *t)).collect();
        // Deleted: the client has it, the folder's window does not (`AddDeletedConversation`). Changed: new, or another digest.
        let mut deleted: Vec<String> = st.known.iter().filter(|k| !in_window.contains_key(k.0.as_str())).map(|k| k.0.clone()).collect();
        let mut changed: Vec<(String, i64, String, Value)> = Vec::new();
        for (id, ldt) in &window {
            let Some(row) = rows.get(id) else { continue };
            let d = digest(row);
            if known.get(id.as_str()).is_none_or(|k| k.1 != d) {
                changed.push((id.clone(), *ldt, d, row.clone()));
            }
        }
        let folder_id = json!({"__type": "FolderId:#Exchange", "Id": folder});
        let mut cut = false;
        let mut new_known: Vec<Known> = st.known.clone();
        for id in deleted.drain(..) {
            if changed_out.len() + deleted_out.len() >= max_changes {
                cut = true;
                break;
            }
            deleted_out.push(json!({"__type": "DeletedConversation:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": id}, "FolderId": folder_id}));
            new_known.retain(|k| k.0 != id);
        }
        for (id, ldt, d, mut row) in changed {
            if changed_out.len() + deleted_out.len() >= max_changes {
                cut = true;
                break;
            }
            if let Some(o) = row.as_object_mut() {
                o.insert("FolderId".into(), folder_id.clone());
            }
            changed_out.push(row);
            match new_known.iter_mut().find(|k| k.0 == id) {
                Some(k) => {
                    k.1 = d;
                    k.2 = ldt;
                }
                None => new_known.push((id, d, ldt)),
            }
        }
        let had_changes = new_known != st.known;
        // Newest first like the view; the client's last row is the oldest it has.
        new_known.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        let oldest = new_known.iter().map(|k| k.2).min();
        st.known = new_known;
        st.sort_by = oldest.map(|t| format!("LDT={}", iso(t))).unwrap_or_default();
        if query_mode || params_changed {
            st.days = days;
            st.min = min;
            st.max = max;
        }
        st.fresh = false;
        if cut {
            includes_last = false;
        }
        if query_mode {
            st.more_items = more_items || cut;
            // `ReadMoreRows`: the query sync is done unless the call was cut short.
            st.need_query = cut;
        } else if had_changes || cut {
            st.need_query = st.need_query || cut;
        }
        if !quick && (query_mode || had_changes) {
            let mut v = json!({"__type": "ConversationViewData:#Exchange", "FolderId": folder_id, "TotalConversationsInView": total, "MoreItemsOnServer": st.more_items});
            if let Some(t) = oldest {
                v["OldestDeliveryTime"] = json!(iso(t));
                v["LastRowInSyncWindow"] = json!([iso(t)]);
            }
            view_data.push(v);
        }
    }
    if quick {
        includes_last = false;
    }
    Answer::Json(json!({"Header": {"ServerVersionInfo": service::server_version_info()}, "Body": {
        "__type": "SyncConversationResponseMessage:#Exchange", "ResponseClass": "Success", "ResponseCode": "NoError", "DescriptiveLinkKey": 0,
        "SyncState": join_states(&states), "IncludesLastItemInRange": includes_last,
        "Conversations": changed_out, "DeletedConversations": deleted_out, "ConversationViewDataList": view_data}}))
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn state_round_trips() {
        let s = FolderState { folder: "AAA=".into(), sort_by: "LDT=2026-12-13T00:00:00Z".into(), instance_key: String::new(), more_items: false, days: 7, min: 10, max: 100, need_query: true, known: vec![("C1/+=".into(), "0123456789abcdef".into(), 5), ("C2".into(), "fedcba9876543210".into(), 9)], fresh: false };
        let text = join_states(std::slice::from_ref(&s));
        let back = split_states(&text, &["AAA=".to_owned()], false).ok().expect("parses");
        assert_eq!((back[0].known.clone(), back[0].days, back[0].min, back[0].max, back[0].need_query), (s.known, 7, 10, 100, true));
        // A folder the request does not name is dropped unless the list is partial.
        assert!(split_states(&text, &["B".to_owned()], false).ok().expect("parses").is_empty());
        assert_eq!(split_states(&text, &["B".to_owned()], true).ok().expect("parses").len(), 1);
    }

    #[test]
    fn foreign_states_are_no_state_and_bad_fields_are_errors() {
        for s in ["", "SS5,a", "SS6,a,b", &"SS6,".repeat(5000)] {
            assert!(split_states(s, &[], true).ok().expect("no state").is_empty(), "{s}");
        }
        assert!(split_states("SS6,F,,,maybe,0,0,0,False,", &["F".to_owned()], false).is_err());
        assert!(split_states("SS6,F,,,True,x,0,0,False,", &["F".to_owned()], false).is_err());
        assert!(split_states("SS6,F,,,True,0,0,0,False,a.b", &["F".to_owned()], false).is_err());
    }
}
