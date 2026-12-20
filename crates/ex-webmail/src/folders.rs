//! Changing the folder tree: `POST /me/mailFolders` and `/me/mailFolders/{id}/childFolders` (new folder),
//! `PATCH /me/mailFolders/{id}` (rename), `DELETE /me/mailFolders/{id}`, `POST /me/mailFolders/{id}/move`, and two
//! folder commands of Outlook's folder menu: `POST .../markAllAsRead` and `POST .../empty`.
//!
//! Every folder named in a request is looked up through the session's [`Tree`] (listed folders of the account, plus
//! the top of the information store as a parent), so another mailbox's folder is a 404. Well-known folders (a role)
//! and the store's own folders cannot be renamed, moved or deleted (EWS: a distinguished folder's `DisplayName` cannot
//! be set, `Store::delete_folder` refuses them). Names follow Outlook's rules: not empty, at most 256 characters, and
//! unique among the siblings ignoring case (MAPI's `MAPI_E_COLLISION`
//!
//! Deleting a folder moves it into Deleted Items, as Outlook does ("Are you sure you want to move the folder {0} and
//! all its contents to Deleted Items?"); a folder already inside Deleted Items is deleted for good ("Are you sure you
//! want to permanently delete the folder {0} and all its contents?"). Emptying Deleted Items or Junk Email deletes
//! their items for good (into Recoverable Items, like a delete from Deleted Items, `messages::delete`) and, for
//! Deleted Items, its subfolders; emptying another folder moves its items to Deleted Items.

use crate::api::{self, Tree, error, folder_json, ok_json};
use crate::messages::{json_body, mutation_error};
use axum::{
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_store::{Account, Flags, Folder, FolderRole};
use serde_json::Value;

/// Longest folder name.
const MAX_NAME_CHARS: usize = 256;

fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder does not exist.")
}

fn denied(what: &str) -> Response {
    error(StatusCode::FORBIDDEN, "ErrorAccessDenied", &format!("A well-known folder can't be {what}."))
}

fn exists() -> Response {
    error(StatusCode::CONFLICT, "ErrorFolderExists", "A folder with this name already exists at this level.")
}

/// A listed folder of the account by id or well-known name.
fn listed<'t>(tree: &'t Tree, id: &str) -> Option<&'t Folder> {
    tree.find(id).filter(|f| tree.listed.iter().any(|l| l.id == f.id))
}

/// A folder that can hold new folders: a listed one or the top of the information store (`msgfolderroot`).
fn parent<'t>(tree: &'t Tree, id: &str) -> Option<&'t Folder> {
    tree.find(id).filter(|f| tree.listed.iter().any(|l| l.id == f.id) || tree.root.as_ref().is_some_and(|r| r.id == f.id))
}

/// A folder the user made (no role, not one of the store's own).
fn is_user_folder(f: &Folder) -> bool {
    f.role.0.is_none() && !f.is_protected()
}

/// `displayName` of a body: trimmed, not empty, at most [`MAX_NAME_CHARS`], no control characters.
fn display_name(o: &serde_json::Map<String, Value>) -> Result<String, Response> {
    let bad = |m: &str| error(StatusCode::BAD_REQUEST, "ErrorInvalidPropertyValue", m);
    let Some(name) = o.get("displayName").and_then(Value::as_str) else {
        return Err(bad("displayName is required."));
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(bad("Add a folder name."));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(bad("Folder names cannot have more than 256 characters."));
    }
    if name.chars().any(char::is_control) {
        return Err(bad("Folder name is not valid."));
    }
    Ok(name.to_owned())
}

/// Another folder of `parent` already has `name` (ignoring case); hidden ones count too (the store keeps names unique).
async fn name_taken(state: &AppState, account: &Account, parent: i64, name: &str, except: Option<i64>) -> Result<bool, Response> {
    let all = state.store.folders(account.id).await.map_err(api::store_error)?;
    let lower = name.to_lowercase();
    Ok(all.iter().any(|f| f.parent_id == Some(parent) && Some(f.id) != except && !f.deleted && f.display_name.to_lowercase() == lower))
}

async fn answer(state: &AppState, account: &Account, id: i64, status: StatusCode) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = tree.listed.iter().find(|f| f.id == id) else { return not_found() };
    let mut r = match folder_json(state, account, &tree, f).await {
        Ok(v) => ok_json(v),
        Err(r) => return r,
    };
    *r.status_mut() = status;
    r
}

/// `POST /me/mailFolders` (`parent` none: below the top of the information store) or
/// `/me/mailFolders/{parent}/childFolders` with `{"displayName":..}`: 201 with the new folder.
pub async fn create(state: &AppState, account: &Account, parent_id: Option<&str>, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    let name = tri!(display_name(&o));
    let tree = tri!(api::tree(state, account).await);
    let parent = match parent_id {
        None => tree.root.as_ref(),
        Some(id) => parent(&tree, id),
    };
    let Some(parent) = parent else { return not_found() };
    match state.store.create_folder(account.id, parent.id, &name, "IPF.Note").await {
        Ok(f) => answer(state, account, f.id, StatusCode::CREATED).await,
        Err(ex_store::Error::Conflict(_)) => exists(),
        Err(e) => mutation_error(e),
    }
}

/// `PATCH /me/mailFolders/{id}` with `{"displayName":..}`: the renamed folder.
pub async fn rename(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    if crate::searchfolders::is_search_folder(state, account, id).await {
        return crate::searchfolders::update(state, account, id, body).await;
    }
    let o = tri!(json_body(body).await);
    let name = tri!(display_name(&o));
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = listed(&tree, id) else { return not_found() };
    if !is_user_folder(f) {
        return denied("renamed");
    }
    if f.display_name != name {
        let parent = f.parent_id.unwrap_or_default();
        if tri!(name_taken(state, account, parent, &name, Some(f.id)).await) {
            return exists();
        }
        if let Err(e) = state.store.update_folder(account.id, f.id, Some(&name), None).await {
            return mutation_error(e);
        }
    }
    answer(state, account, f.id, StatusCode::OK).await
}

/// Moves a user folder below `dest` after the checks Outlook's move makes: not into itself or below it, and no
/// sibling of the same name there.
async fn move_folder(state: &AppState, account: &Account, f: &Folder, dest: &Folder) -> Result<(), Response> {
    if f.parent_id == Some(dest.id) {
        return Ok(());
    }
    if name_taken(state, account, dest.id, &f.display_name, Some(f.id)).await? {
        return Err(exists());
    }
    match state.store.update_folder(account.id, f.id, None, Some(dest.id)).await {
        Ok(_) => Ok(()),
        Err(ex_store::Error::Invalid(_)) => Err(error(StatusCode::BAD_REQUEST, "ErrorMoveCopyFailed", "A folder can't be moved into itself.")),
        Err(e) => Err(mutation_error(e)),
    }
}

/// `POST /me/mailFolders/{id}/move` with `{"destinationId":..}` (a folder id, a well-known name or `msgfolderroot`):
/// 201 with the moved folder.
pub async fn move_to(state: &AppState, account: &Account, id: &str, body: Body) -> Response {
    let o = tri!(json_body(body).await);
    let Some(dest) = o.get("destinationId").and_then(Value::as_str).filter(|d| !d.is_empty() && d.len() <= 64) else {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "destinationId is required.");
    };
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = listed(&tree, id) else { return not_found() };
    if !is_user_folder(f) {
        return denied("moved");
    }
    let Some(dest) = parent(&tree, dest) else {
        return error(StatusCode::BAD_REQUEST, "ErrorInvalidIdMalformed", "The destination folder does not exist.");
    };
    tri!(move_folder(state, account, f, dest).await);
    answer(state, account, f.id, StatusCode::CREATED).await
}

/// True when `f` is Deleted Items or below it.
fn in_deleted_items(tree: &Tree, f: &Folder) -> bool {
    let mut cur = Some(f);
    while let Some(c) = cur {
        if c.role.0 == Some(FolderRole::DeletedItems) {
            return true;
        }
        cur = c.parent_id.and_then(|p| tree.listed.iter().find(|x| x.id == p));
    }
    false
}

/// `DELETE /me/mailFolders/{id}`: into Deleted Items, or for good from inside Deleted Items.
pub async fn delete(state: &AppState, account: &Account, id: &str) -> Response {
    if crate::searchfolders::is_search_folder(state, account, id).await {
        return crate::searchfolders::delete(state, account, id).await;
    }
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = listed(&tree, id) else { return not_found() };
    if !is_user_folder(f) {
        return denied("deleted");
    }
    let deleted_items = tree.listed.iter().find(|x| x.role.0 == Some(FolderRole::DeletedItems));
    match deleted_items {
        Some(d) if !in_deleted_items(&tree, f) => tri!(move_folder(state, account, f, d).await),
        _ => {
            if let Err(e) = state.store.delete_folder(account.id, f.id).await {
                return mutation_error(e);
            }
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /me/mailFolders/{id}/markAllAsRead`: every item of the folder read (EWS `MarkAllItemsAsRead`); 204.
pub async fn mark_all_read(state: &AppState, account: &Account, id: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = listed(&tree, id) else { return not_found() };
    let items = match state.store.items(account.id, f.id).await {
        Ok(i) => i,
        Err(e) => return api::store_error(e),
    };
    let updates: Vec<(i64, Flags)> = items.iter().filter(|i| !i.flags.contains(Flags::SEEN)).map(|i| (i.id, i.flags.with(Flags::SEEN))).collect();
    if let Err(e) = state.store.set_flags_many(account.id, &updates).await {
        return mutation_error(e);
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /me/mailFolders/{id}/empty`: Deleted Items and Junk Email are emptied for good (Deleted Items with its
/// subfolders); any other folder's items go to Deleted Items. 204.
pub async fn empty(state: &AppState, account: &Account, id: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let Some(f) = listed(&tree, id) else { return not_found() };
    let deleted_items = tree.listed.iter().find(|x| x.role.0 == Some(FolderRole::DeletedItems)).map(|x| x.id);
    let for_good = matches!(f.role.0, Some(FolderRole::DeletedItems | FolderRole::JunkEmail)) || deleted_items.is_none();
    let items = match state.store.items(account.id, f.id).await {
        Ok(i) => i,
        Err(e) => return api::store_error(e),
    };
    for it in items {
        let done = match deleted_items {
            Some(d) if !for_good => state.store.move_item(account.id, it.id, d).await.map(|_| ()),
            _ => state.store.delete_item(account.id, it.id).await,
        };
        match done {
            Ok(()) | Err(ex_store::Error::NotFound) => {}
            Err(e) => return mutation_error(e),
        }
    }
    if f.role.0 == Some(FolderRole::DeletedItems) {
        for c in tree.listed.iter().filter(|c| c.parent_id == Some(f.id) && is_user_folder(c)) {
            match state.store.delete_folder(account.id, c.id).await {
                Ok(()) | Err(ex_store::Error::NotFound) => {}
                Err(e) => return mutation_error(e),
            }
        }
    }
    StatusCode::NO_CONTENT.into_response()
}
