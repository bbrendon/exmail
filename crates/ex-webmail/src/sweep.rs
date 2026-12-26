//! Sweep (`/me/sweep`): 365's ribbon command that takes one action on all the messages of a sender in a folder (delete,
//! archive or move; all of them, all but the newest, or the ones older than N days), once or as a standing rule.
//!
//! * `POST /me/sweep` `{sender, folderId, action: delete|archive|move, destinationId?, mode: all|keepLatest|olderThan,
//!   days?, always?}` runs it now; with `always` it also keeps the rule (one per sender and folder).
//! * `GET /me/sweep/rules`, `DELETE /me/sweep/rules/{id}`: Settings > Mail > Sweep ("Sweep rules", `bPqeNb`).
//! * `POST /me/sweep/run`: runs every rule (the client calls it when the mailbox opens; there is no mailbox assistant in
//!   exmail that would do it on a timer, as Exchange's `SweepRulesProcessor` does).
//!
//! The selection is Exchange's `Folder.MoveAllItemsFromSender` (OWA `ApplyBulkItemAction`, `ex-owa/src/bulkactions.rs`):
//! the sender's messages newest first, all but the newest `keepN`, or those received before `now - keepN days`; a sweep
//! rule's `SkipFlaggedItems` / `SkipPinnedItems` default to false (`SweepRule` ctor). Delete is Outlook's Delete: into
//! Deleted Items. Rules are kept as the account setting `webmail.sweepRules` (EWS `GetSweepRules` of exmail's OWA is empty).

use crate::api::{self, error, method_not_allowed, ok_json, store_error};
use crate::calendar::json_body;
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{Duration, Utc};
use ex_http::AppState;
use ex_store::{Account, Flags, FolderRole};
use serde_json::{Map, Value, json};

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

const KEY: &str = "webmail.sweepRules";
const MAX_RULES: usize = 100;
/// `Folder.MoveAllItemsFromSender`: `keepN` is at most 20 (OWA `ApplyBulkItemAction`).
const MAX_KEEP: i64 = 20;
const MAX_DAYS: i64 = 3650;

pub fn claims(segs: &[&str]) -> bool {
    matches!(segs, ["sweep", ..])
}

pub async fn route(state: &AppState, account: &Account, segs: &[&str], method: &Method, body: Body) -> Response {
    match (segs, method) {
        (["sweep"], &Method::POST) => sweep(state, account, body).await,
        (["sweep", "rules"], &Method::GET) => {
            let rules = rules_of(state, account).await;
            let tree = tri!(api::tree(state, account).await);
            let name = |id: &str| tree.find(id).map(|f| f.display_name.clone()).unwrap_or_default();
            ok_json(json!({ "value": rules.iter().map(|r| {
                let mut r = r.clone();
                r["folderName"] = name(r["folderId"].as_str().unwrap_or_default()).into();
                r["destinationName"] = name(r["destinationId"].as_str().unwrap_or_default()).into();
                r
            }).collect::<Vec<_>>() }))
        }
        (["sweep", "rules", id], &Method::DELETE) => {
            let mut rules = rules_of(state, account).await;
            let before = rules.len();
            let read = rules.clone();
            rules.retain(|r| r["id"].as_str() != Some(*id));
            if rules.len() == before {
                return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The sweep rule does not exist.");
            }
            tri!(save(state, account, read, &rules).await);
            StatusCode::NO_CONTENT.into_response()
        }
        (["sweep", "run"], &Method::POST) => {
            let rules = rules_of(state, account).await;
            let mut moved = 0;
            for r in &rules {
                moved += tri!(apply(state, account, r).await);
            }
            ok_json(json!({ "moved": moved }))
        }
        (["sweep"] | ["sweep", "run"], _) => method_not_allowed("POST"),
        (["sweep", "rules"], _) => method_not_allowed("GET"),
        (["sweep", "rules", _], _) => method_not_allowed("DELETE"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

async fn rules_of(state: &AppState, account: &Account) -> Vec<Value> {
    match state.store.get_config(account.id, KEY).await {
        Ok(Some(Value::Object(m))) => m.get("rules").and_then(Value::as_array).cloned().unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Stores the rules that were read as `read` and are `rules` now, keeping what another request changed meanwhile.
async fn save(state: &AppState, account: &Account, read: Vec<Value>, rules: &[Value]) -> Result<(), Response> {
    const RULES: ex_store::Shape = ex_store::Shape::Record(&[("rules", ex_store::Shape::Objects { id: "id", name: None, item: &ex_store::Shape::Record(&[]) })]);
    let object = |rules: Vec<Value>| Map::from_iter([("rules".to_owned(), Value::Array(rules))]);
    let limit = [("rules", MAX_RULES, "There are too many sweep rules.")];
    state.store.save_config_object_limited(account.id, KEY, object(read), object(rules.to_vec()), RULES, &[], &limit).await.map_err(store_error)
}

fn bad(text: &str) -> Response {
    error(StatusCode::BAD_REQUEST, "BadRequest", text)
}

fn first_address(s: &str) -> &str {
    s.split([',', ';']).next().unwrap_or_default().trim()
}

async fn sweep(state: &AppState, account: &Account, body: Body) -> Response {
    let o = tri!(json_body(body, 16 << 10).await);
    let text = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default().trim().to_owned();
    let sender = text("sender").to_ascii_lowercase();
    if sender.is_empty() || sender.len() > 320 || !sender.contains('@') {
        return bad("sender must be an address.");
    }
    let action = text("action");
    if !["delete", "archive", "move"].contains(&action.as_str()) {
        return bad("action must be delete, archive or move.");
    }
    let mode = text("mode");
    let days = o.get("days").and_then(Value::as_i64).unwrap_or(10);
    let keep = o.get("keep").and_then(Value::as_i64).unwrap_or(1);
    match mode.as_str() {
        "all" => {}
        "keepLatest" if (0..=MAX_KEEP).contains(&keep) => {}
        "olderThan" if (1..=MAX_DAYS).contains(&days) => {}
        _ => return bad("mode must be all, keepLatest or olderThan, with days (1 to 3650) or keep (0 to 20) in range."),
    }
    let tree = tri!(api::tree(state, account).await);
    let Some(folder) = tree.find(&text("folderId")) else { return bad("folderId does not exist.") };
    let destination = if action == "move" {
        match tree.find(&text("destinationId")) {
            Some(d) => Some(d.id.to_string()),
            None => return bad("destinationId does not exist."),
        }
    } else {
        None
    };
    let rule = json!({
        "id": format!("{}-{}", sender, folder.id),
        "sender": sender,
        "folderId": folder.id.to_string(),
        "action": action,
        "destinationId": destination,
        "mode": mode,
        "days": days,
        "keep": keep,
    });
    let moved = tri!(apply(state, account, &rule).await);
    let always = o.get("always").and_then(Value::as_bool).unwrap_or(false);
    if always {
        let mut rules = rules_of(state, account).await;
        let read = rules.clone();
        rules.retain(|r| r["id"] != rule["id"]);
        if rules.len() >= MAX_RULES {
            return bad("There are too many sweep rules.");
        }
        rules.push(rule.clone());
        tri!(save(state, account, read, &rules).await);
    }
    ok_json(json!({ "moved": moved, "rule": if always { rule } else { Value::Null } }))
}

/// Runs one rule: its sender's messages of the folder, as `Folder.MoveAllItemsFromSender` picks them.
async fn apply(state: &AppState, account: &Account, rule: &Value) -> Result<usize, Response> {
    let st = &state.store;
    let tree = api::tree(state, account).await?;
    let (Some(sender), Some(folder)) = (rule["sender"].as_str(), rule["folderId"].as_str().and_then(|f| tree.find(f))) else { return Ok(0) };
    let dest = match rule["action"].as_str() {
        Some("delete") => tree.listed.iter().find(|f| f.role.0 == Some(FolderRole::DeletedItems)).map(|f| f.id),
        Some("archive") => match tree.find("archive") {
            Some(a) => Some(a.id),
            None => Some(crate::messages::archive_folder(state, account, &tree).await?),
        },
        _ => rule["destinationId"].as_str().and_then(|d| tree.find(d)).map(|f| f.id),
    };
    let Some(dest) = dest else { return Ok(0) };
    if dest == folder.id {
        return Ok(0);
    }
    let mut items: Vec<_> = st
        .items(account.id, folder.id)
        .await
        .map_err(store_error)?
        .into_iter()
        .filter(|i| !i.flags.contains(Flags::ASSOCIATED) && first_address(&i.from_addr).eq_ignore_ascii_case(sender))
        .collect();
    items.sort_by(|a, b| b.received_at.cmp(&a.received_at).then(b.id.cmp(&a.id)));
    let picked: Vec<_> = match rule["mode"].as_str() {
        Some("keepLatest") => items.iter().skip(rule["keep"].as_i64().unwrap_or(1).clamp(0, MAX_KEEP) as usize).collect(),
        Some("olderThan") => {
            let cutoff = Utc::now() - Duration::days(rule["days"].as_i64().unwrap_or(10).clamp(1, MAX_DAYS));
            items.iter().filter(|i| i.received_at < cutoff).collect()
        }
        _ => items.iter().collect(),
    };
    let mut n = 0;
    for i in picked {
        if st.move_item(account.id, i.id, dest).await.is_ok() {
            n += 1;
        }
    }
    Ok(n)
}
