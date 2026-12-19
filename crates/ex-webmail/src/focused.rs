//! Focused / Other (new Outlook on the web's Focused Inbox).
//!
//! Exchange stores a message's classification as `ItemSchema.InferenceClassification` (`Focused` 0, `Other` 1: EWS and
//! OWA read the same value, `ex_store::focused`) and a sender's "Always move to Focused / Other" as an override
//! (`ClassificationOverride`, `FolderSchema.InferenceClassificationOverrides`); the delivery classifier is
//! `ex_smtp::focused`. The shapes here follow Graph's `inferenceClassification`:
//!
//! * `GET /me/mailFolders/{id}/messages?$filter=inferenceClassification eq 'focused'|'other'` (also on the conversation
//!   list) and the `inferenceClassification` member of every message row;
//! * `PATCH /me/messages/{id}` with `inferenceClassification` (`focused` / `other`): "Move to Focused / Other" for that
//!   message ([`apply_patch`]);
//! * `GET|POST /me/inferenceClassification/overrides`, `DELETE .../overrides/{address}`: "Always move to ..." (a POST also
//!   reclassifies the sender's messages in the Inbox).

use crate::api::{error, ok_json, store_error};
use crate::messages;
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_store::{Account, FolderRole};
use serde_json::{Map, Value, json};

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

pub fn claims(segs: &[&str]) -> bool {
    matches!(segs, ["inferenceClassification", ..])
}

/// `"focused"` -> `Some(false)`, `"other"` -> `Some(true)` (Graph's `inferenceClassificationType`).
pub(crate) fn parse_class(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "focused" => Some(false),
        "other" => Some(true),
        _ => None,
    }
}

pub(crate) fn class_name(other: bool) -> &'static str {
    if other { "other" } else { "focused" }
}

/// `inferenceClassification` of a PATCH body: moves the message to Focused or Other.
pub(crate) async fn apply_patch(state: &AppState, account: &Account, id: &str, v: &Value) -> Result<(), Response> {
    let Some(other) = v.as_str().and_then(parse_class) else {
        return Err(error(StatusCode::BAD_REQUEST, "BadRequest", "inferenceClassification must be focused or other."));
    };
    let tree = crate::api::tree(state, account).await?;
    let item = messages::find(state, account, &tree, id).await?;
    state.store.set_item_classification(account.id, item.id, Some(other)).await.map(|_| ()).map_err(messages::mutation_error)
}

fn override_json(address: &str, other: bool) -> Value {
    json!({ "id": address, "classifyAs": class_name(other), "senderEmailAddress": { "name": "", "address": address } })
}

pub async fn route(state: &AppState, account: &Account, segs: &[&str], method: &Method, body: Body) -> Response {
    match (segs, method) {
        (["inferenceClassification", "overrides"], &Method::GET) => {
            let mut all: Vec<(String, bool)> = tri!(state.store.classification_overrides(account.id).await.map_err(store_error)).into_iter().collect();
            all.sort();
            ok_json(json!({ "value": all.iter().map(|(a, o)| override_json(a, *o)).collect::<Vec<_>>() }))
        }
        (["inferenceClassification", "overrides"], &Method::POST) => {
            let o: Map<String, Value> = tri!(messages::json_body(body).await);
            let other = o.get("classifyAs").and_then(Value::as_str).and_then(parse_class);
            let address = o.get("senderEmailAddress").and_then(|s| s.get("address")).and_then(Value::as_str).map(|a| a.trim().to_ascii_lowercase());
            let (Some(other), Some(address)) = (other, address.filter(|a| a.contains('@') && a.len() <= 320 && !a.contains(char::is_whitespace))) else {
                return error(StatusCode::BAD_REQUEST, "BadRequest", "classifyAs (focused or other) and senderEmailAddress.address are required.");
            };
            tri!(state.store.set_classification_override(account.id, &address, Some(other)).await.map_err(store_error));
            // The sweep `MoveAllItemsFromSenderToFocusedOther` classifies the sender's existing messages too.
            if let Ok(inbox) = state.store.folder_by_role(account.id, FolderRole::Inbox).await {
                tri!(state.store.classify_folder_from_sender(account.id, inbox.id, &address, other).await.map_err(store_error));
            }
            let mut r = ok_json(override_json(&address, other));
            *r.status_mut() = StatusCode::CREATED;
            r
        }
        (["inferenceClassification", "overrides"], _) => crate::api::method_not_allowed("GET, POST"),
        (["inferenceClassification", "overrides", address], &Method::DELETE) => {
            let address = percent_encoding::percent_decode_str(address).decode_utf8_lossy().to_ascii_lowercase();
            tri!(state.store.set_classification_override(account.id, &address, None).await.map_err(store_error));
            StatusCode::NO_CONTENT.into_response()
        }
        (["inferenceClassification", "overrides", _], _) => crate::api::method_not_allowed("DELETE"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}
