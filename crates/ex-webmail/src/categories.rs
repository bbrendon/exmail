//! `/me/outlook/masterCategories` (Graph's `outlookCategory`): the master category list, kept where Exchange keeps it,
//! the `CategoryList` configuration message of the Calendar folder that OWA, EWS (`GetUserConfiguration`) and
//! Outlook read and write (`ex_owa::shared_options::change_master_list`: the same document handling, defaults and
//! checks as OWA's `UpdateMasterCategoryList`).
//!
//! A category's `id` is its GUID; `color` is `none` or `preset0`..`preset24` (Exchange's colour -1..24). Graph does
//! not rename a category (`displayName` is fixed once created), and neither does this API.

use crate::api::{error, method_not_allowed, ok_json};
use crate::messages::json_body;
use axum::{
    body::Body,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_owa::shared_options::{ListChange, ListError, MasterCategory, change_master_list, master_categories};
use ex_store::Account;
use serde_json::{Value, json};

pub fn claims(segs: &[&str]) -> bool {
    matches!(segs, ["outlook", "masterCategories", ..])
}

pub async fn route(state: &AppState, account: &Account, segs: &[&str], method: &Method, body: Body) -> Response {
    match (segs, method) {
        (["outlook", "masterCategories"], &Method::GET | &Method::HEAD) => list(state, account).await,
        (["outlook", "masterCategories"], &Method::POST) => create(state, account, body).await,
        (["outlook", "masterCategories"], _) => method_not_allowed("GET, POST"),
        (["outlook", "masterCategories", id], &Method::GET | &Method::HEAD) => match find(state, account, id).await {
            Ok(c) => ok_json(category_json(&c)),
            Err(r) => r,
        },
        (["outlook", "masterCategories", id], &Method::PATCH) => recolor(state, account, id, body).await,
        (["outlook", "masterCategories", id], &Method::DELETE) => delete(state, account, id).await,
        (["outlook", "masterCategories", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

fn guid_text(c: &MasterCategory) -> String {
    c.guid.trim_matches(['{', '}']).to_ascii_lowercase()
}

pub(crate) fn color_name(color: i32) -> String {
    if (0..=24).contains(&color) { format!("preset{color}") } else { "none".into() }
}

fn parse_color(v: &Value) -> Result<i32, Response> {
    let s = v.as_str().ok_or_else(bad_color)?;
    if s.eq_ignore_ascii_case("none") {
        return Ok(-1);
    }
    match s.strip_prefix("preset").and_then(|n| n.parse::<i32>().ok()) {
        Some(n) if (0..=24).contains(&n) && s.len() <= 8 => Ok(n),
        _ => Err(bad_color()),
    }
}

fn bad_color() -> Response {
    error(StatusCode::BAD_REQUEST, "ErrorInvalidArgument", "color must be none or preset0 to preset24.")
}

fn category_json(c: &MasterCategory) -> Value {
    json!({ "id": guid_text(c), "displayName": c.name, "color": color_name(c.color) })
}

fn unavailable() -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "ErrorMailboxStoreUnavailable", "The category list could not be read or saved.")
}

async fn all(state: &AppState, account: &Account) -> Result<Vec<MasterCategory>, Response> {
    master_categories(state, account).await.ok_or_else(unavailable)
}

async fn find(state: &AppState, account: &Account, id: &str) -> Result<MasterCategory, Response> {
    let id = id.trim_matches(['{', '}']).to_ascii_lowercase();
    all(state, account).await?.into_iter().find(|c| guid_text(c) == id).ok_or_else(|| error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The category does not exist."))
}

fn list_error(e: ListError) -> Response {
    match e {
        ListError::Unavailable => unavailable(),
        ListError::Invalid => error(StatusCode::BAD_REQUEST, "ErrorInvalidArgument", "A category name has 1 to 255 characters and no comma."),
        ListError::Exists => error(StatusCode::CONFLICT, "ErrorDuplicateCategory", "A category with this name already exists."),
        ListError::NotFound => error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The category does not exist."),
    }
}

/// `GET`: the list in its stored order (seeded with Exchange's six default categories when empty).
async fn list(state: &AppState, account: &Account) -> Response {
    match all(state, account).await {
        Ok(cats) => ok_json(json!({ "value": cats.iter().map(category_json).collect::<Vec<_>>() })),
        Err(r) => r,
    }
}

/// `POST` `{displayName, color}`: 201 with the new category; 409 when the name exists (any case).
async fn create(state: &AppState, account: &Account, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    let Some(name) = o.get("displayName").and_then(Value::as_str).map(str::trim) else {
        return error(StatusCode::BAD_REQUEST, "ErrorInvalidArgument", "displayName is required.");
    };
    let color = match o.get("color") {
        None | Some(Value::Null) => -1,
        Some(v) => tri!(parse_color(v)),
    };
    match change_master_list(state, account, ListChange::Add { name: name.to_owned(), color }).await {
        Ok(cats) => match cats.iter().find(|c| c.name.eq_ignore_ascii_case(name)) {
            Some(c) => {
                let mut r = ok_json(category_json(c));
                *r.status_mut() = StatusCode::CREATED;
                r
            }
            None => unavailable(),
        },
        Err(e) => list_error(e),
    }
}

/// `PATCH /{id}` `{color}`.
async fn recolor(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    if o.keys().any(|k| k != "color" && k != "id") {
        if o.contains_key("displayName") {
            return error(StatusCode::BAD_REQUEST, "ErrorInvalidArgument", "displayName cannot be changed.");
        }
        return error(StatusCode::BAD_REQUEST, "ErrorInvalidArgument", "Only color can be changed.");
    }
    let Some(color) = o.get("color") else { return error(StatusCode::BAD_REQUEST, "ErrorInvalidArgument", "color is required.") };
    let color = tri!(parse_color(color));
    let c = tri!(find(state, account, id).await);
    match change_master_list(state, account, ListChange::Recolor { name: c.name.clone(), color }).await {
        Ok(cats) => match cats.iter().find(|x| x.guid == c.guid) {
            Some(x) => ok_json(category_json(x)),
            None => unavailable(),
        },
        Err(e) => list_error(e),
    }
}

/// `DELETE /{id}`: 204. Messages keep the name (Outlook then shows it without a colour), as in Exchange.
async fn delete(state: &AppState, account: &Account, id: &str) -> Response {
    let c = tri!(find(state, account, id).await);
    match change_master_list(state, account, ListChange::Remove { name: c.name }).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => list_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(color_name(-1), "none");
        assert_eq!(color_name(24), "preset24");
        assert_eq!(parse_color(&json!("preset7")).ok(), Some(7));
        assert_eq!(parse_color(&json!("None")).ok(), Some(-1));
        assert!(parse_color(&json!("preset25")).is_err());
        assert!(parse_color(&json!("preset007")).is_err());
        assert!(parse_color(&json!(3)).is_err());
    }
}
