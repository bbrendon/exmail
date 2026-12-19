//! `POST /me/messages/{id}/markAsJunk` and `/markAsNotJunk` (Graph beta's message actions): Outlook's Report junk and
//! Not junk. They are EWS `MarkAsJunk` (`ex_ews::run_operation`), so the junk lists change exactly as Exchange's
//! `MarkAsJunk.InternalMarkAsJunk` changes them (the sender onto Blocked Senders and off the safe lists, or onto Safe
//! Senders and off Blocked Senders; never the user's own or an internal address) and the message moves to Junk Email
//! or back to the Inbox. The answer is the moved message.

use crate::api::{self, error, ok_json};
use crate::messages::{self, find};
use crate::rules::{NS, descendant, esc, ews};
use axum::{http::StatusCode, response::Response};
use ex_http::AppState;
use ex_store::Account;

pub async fn mark(state: &AppState, account: &Account, id: &str, junk: bool) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    let ids = ex_ews::EwsIds::new(account);
    let xml = format!(
        "<m:MarkAsJunk {NS} IsJunk=\"{junk}\" MoveItem=\"true\"><m:ItemIds><t:ItemId Id=\"{}\"/></m:ItemIds></m:MarkAsJunk>",
        esc(&ids.item_of(&item))
    );
    let d = tri!(ews(state, account, xml).await);
    if descendant(&d, "ResponseCode").is_none_or(|c| c.text.trim() != "NoError") {
        tracing::warn!(code = descendant(&d, "ResponseCode").map(|c| c.text.trim().to_owned()).unwrap_or_default(), "web mail: MarkAsJunk failed");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError", "The message could not be reported.");
    }
    // The message where it is now (moved, or in place when nothing moved).
    let moved = descendant(&d, "MovedItemId").and_then(|m| m.attrs.iter().find(|(k, _)| k == "Id")).and_then(|(_, v)| ids.item_store_id(v)).unwrap_or(item.id);
    let item = match state.store.item(account.id, moved).await {
        Ok(i) => i,
        Err(e) => return messages::mutation_error(e),
    };
    match messages::summary_of(state, &item).await {
        Ok(v) => ok_json(v),
        Err(r) => r,
    }
}
