//! Read receipts on the reading side: a message that asks for one (`Disposition-Notification-To`) is stored with
//! `READ_RECEIPT_PENDING`, and the store sends the receipt (an MDN, `ex_smtp::receipts`) when the message becomes
//! read. The user's option decides what marking a message read does here:
//!
//! * always: the read mark sends the receipt, as for every other client;
//! * never: the read mark clears the pending bits (MAPI `rfSuppressReceipt`), nothing is sent;
//! * ask: the receipt waits (`ex_smtp::receipts::ASK_KEY`), the reading pane shows "The sender has requested a read
//!   receipt" and `POST /me/messages/{id}/sendReadReceipt` answers it (OWA: `SendReadReceipt`).

use crate::api::{self, error};
use crate::messages::{find, mutation_error};
use crate::messages::json_body;
use axum::{
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_owa::shared_options as so;
use ex_store::{Account, Flags, Item};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Ask,
    Always,
    Never,
}

/// `Mode` of the `ReadReceiptResponse` message option (0 ask, 1 always, 2 never).
pub(crate) fn mode_of(v: Option<u64>) -> Mode {
    match v {
        Some(1) => Mode::Always,
        Some(2) => Mode::Never,
        _ => Mode::Ask,
    }
}

pub(crate) async fn mode(state: &AppState, account: &Account) -> Mode {
    mode_of(so::message_options(state, account).await.get("ReadReceiptResponse").and_then(Value::as_u64))
}

/// `readReceiptPending` of a message JSON: the sender asked for a receipt and none has been sent or refused yet.
pub(crate) fn pending_field(v: &mut Value, item: &Item) {
    v["readReceiptPending"] = json!(item.flags.contains(Flags::READ_RECEIPT_PENDING));
}

/// The flags a read mark writes for a message with a receipt pending, per the user's option (see the module).
pub(crate) async fn on_read(state: &AppState, account: &Account, item: &Item, flags: Flags) -> Flags {
    if item.flags.contains(Flags::SEEN) || !flags.contains(Flags::SEEN) || !item.flags.contains(Flags::READ_RECEIPT_PENDING) {
        return flags;
    }
    match mode(state, account).await {
        Mode::Always => flags,
        Mode::Never => flags.without(Flags::READ_RECEIPT_PENDING).without(Flags::NOT_READ_RECEIPT_PENDING),
        Mode::Ask => {
            let mut props = if item.props.is_object() { item.props.clone() } else { json!({}) };
            props[ex_smtp::receipts::ASK_KEY] = json!(true);
            // Before the read flag: the store's receipt watcher looks at the item when it becomes read.
            let _ = state.store.update_props(account.id, item.id, &item.subject, &props).await;
            flags
        }
    }
}

/// `POST /me/messages/{id}/sendReadReceipt` with `send` (true: send it, false: don't): answers the "sender has
/// requested a read receipt" bar. Either way nothing is pending afterwards; 204.
pub async fn answer(state: &AppState, actor: &Account, account: &Account, id: &str, body: Body) -> Response {
    let o = match json_body(body).await {
        Ok(o) => o,
        Err(r) => return r,
    };
    let Some(send) = o.get("send").and_then(Value::as_bool) else {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "send must be true or false.");
    };
    let tree = match api::tree(state, account).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let item = match find(state, account, &tree, id).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    if item.flags.contains(Flags::READ_RECEIPT_PENDING) {
        if send {
            // The receipt goes out in the name of the mailbox.
            if let Err(r) = crate::mailboxes::require_send_as(state, actor, account).await {
                return r;
            }
            if let Err(e) = ex_smtp::receipts::send_read_receipt(state, account.id, &item).await {
                tracing::warn!(error = %e, item = item.id, "web mail: the read receipt could not be sent");
                return error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The read receipt could not be sent.");
            }
        } else {
            let cleared = item.flags.without(Flags::READ_RECEIPT_PENDING).without(Flags::NOT_READ_RECEIPT_PENDING);
            if let Err(e) = state.store.set_flags(account.id, item.id, cleared, None).await {
                return mutation_error(e);
            }
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_option_maps_like_exchange() {
        assert_eq!((mode_of(Some(0)), mode_of(Some(1)), mode_of(Some(2)), mode_of(None)), (Mode::Ask, Mode::Always, Mode::Never, Mode::Ask));
    }
}
