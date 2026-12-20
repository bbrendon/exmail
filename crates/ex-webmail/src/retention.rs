//! "Assign policy" of a message and of a folder (365: Advanced actions > Assign policy; folder menu > Assign policy):
//! `GET|POST /me/messages/{id}/retentionPolicy` and `/me/mailFolders/{id}/retentionPolicy`.
//!
//! The tags to offer are `GET /me/settings/retentionPolicies` (the mailbox's `MRM` tag list). Assigning writes the
//! retention properties the way Exchange does (`ex_directory::mrm::assign_item_tag` / `assign_folder_tag`:
//! `PolicyTagHelper.SetPolicyTagForDeleteOnItem` / `...OnFolder`); a `null` tag is "Use parent folder policy"
//! (`ClearPolicyTagForDelete...`). The Managed Folder Assistant then enforces the tag like any other.

use crate::api::{self, error, ok_json};
use crate::messages::{self, json_body, mutation_error};
use axum::{body::Body, http::StatusCode, response::Response};
use ex_directory::mrm::{self, AssignError};
use ex_http::AppState;
use ex_store::Account;
use ex_store::mrm::RetentionProps;
use serde_json::{Value, json};
use uuid::Uuid;

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

/// `{ "id": <RetentionId or null>, "isExplicit": bool }` of the properties of an item or folder.
fn state_json(p: &RetentionProps, folder: bool) -> Value {
    let explicit = if folder { p.flags.is_some_and(|f| f & ex_store::mrm::flags::EXPLICIT_TAG != 0) } else { p.period.is_some() };
    json!({ "id": p.policy_tag.map(|g| g.to_string()), "isExplicit": explicit && p.policy_tag.is_some() })
}

/// The tag of a POST body: a GUID, or null / missing for "Use parent folder policy".
fn tag_of(o: &serde_json::Map<String, Value>) -> Result<Option<Uuid>, Response> {
    match o.get("retentionId") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => match Uuid::parse_str(s.trim()) {
            Ok(g) if g.is_nil() => Ok(None),
            Ok(g) => Ok(Some(g)),
            Err(_) => Err(error(StatusCode::BAD_REQUEST, "ErrorInvalidRetentionTagNone", "retentionId is not a GUID.")),
        },
        Some(_) => Err(error(StatusCode::BAD_REQUEST, "ErrorInvalidRetentionTagNone", "retentionId is not a GUID.")),
    }
}

fn assign_error(e: AssignError) -> Response {
    match e {
        AssignError::UnknownTag => error(StatusCode::BAD_REQUEST, "ErrorInvalidRetentionTagNone", "The retention tag is not in the mailbox's retention policy."),
        AssignError::Invisible => error(StatusCode::BAD_REQUEST, "ErrorInvalidRetentionTagInvisible", "The retention tag is not available to users."),
        AssignError::TypeMismatch => error(StatusCode::BAD_REQUEST, "ErrorInvalidRetentionTagTypeMismatch", "The retention tag is not a delete policy."),
        AssignError::Store(e) => mutation_error(e),
    }
}

pub async fn message(state: &AppState, account: &Account, id: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(messages::find(state, account, &tree, id).await);
    match state.store.item_retention(account.id, item.id).await {
        Ok(p) => ok_json(state_json(&p, false)),
        Err(e) => mutation_error(e),
    }
}

pub async fn assign_message(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    let tag = tri!(tag_of(&o));
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(messages::find(state, account, &tree, id).await);
    if let Err(e) = mrm::assign_item_tag(&state.store, account.id, item.id, tag).await {
        return assign_error(e);
    }
    match state.store.item_retention(account.id, item.id).await {
        Ok(p) => ok_json(state_json(&p, false)),
        Err(e) => mutation_error(e),
    }
}

pub async fn folder(state: &AppState, account: &Account, id: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = tree.find(id).filter(|f| tree.listed.iter().any(|l| l.id == f.id)) else { return folder_not_found() };
    match state.store.folder_retention(account.id, f.id).await {
        Ok(p) => ok_json(state_json(&p, true)),
        Err(e) => mutation_error(e),
    }
}

pub async fn assign_folder(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    let tag = tri!(tag_of(&o));
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = tree.find(id).filter(|f| tree.listed.iter().any(|l| l.id == f.id)) else { return folder_not_found() };
    if let Err(e) = mrm::assign_folder_tag(&state.store, account.id, f.id, tag).await {
        return assign_error(e);
    }
    match state.store.folder_retention(account.id, f.id).await {
        Ok(p) => ok_json(state_json(&p, true)),
        Err(e) => mutation_error(e),
    }
}

fn folder_not_found() -> Response {
    error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder does not exist.")
}
