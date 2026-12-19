//! Mailboxes other than the user's own ("Open another mailbox" of Outlook on the web).
//!
//! `/mail/api/v1/users/{address}/...` is `/mail/api/v1/me/...` of another mailbox, as in Microsoft Graph. The
//! session stays the signed-in user's, and every request checks the right again: FullAccess on the mailbox, granted
//! directly or through a group. A mailbox without that
//! right and an address without a mailbox answer the same, so the answer does not say which addresses exist.
//!
//! FullAccess does not include sending: a message goes out with the signed-in user as the submitter, so the
//! transport decides by that user's SendAs / SendOnBehalf grants ([`crate::compose`]). What goes out in the name of
//! the mailbox without naming the user (meeting messages, a message sent later) needs SendAs ([`require_send_as`]).

use crate::api::{error, ok_json};
use axum::{http::StatusCode, response::Response};
use ex_directory::{SendPermission, Snapshot};
use ex_http::AppState;
use ex_store::{Account, AccountKind};
use serde_json::{Value, json};
use std::sync::Arc;

async fn snapshot(state: &AppState) -> Result<Arc<Snapshot>, Response> {
    ex_http::directory(state).snapshot().await.map_err(|e| {
        tracing::error!(error = %e, "directory unavailable for another mailbox (web mail)");
        error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached.")
    })
}

/// The mailbox `segment` (a percent-encoded address) names, when `actor` may open it.
pub(crate) async fn open(state: &AppState, actor: &Account, segment: &str) -> Result<Account, Response> {
    let denied = || error(StatusCode::FORBIDDEN, "ErrorAccessDenied", "You don't have permission to open this mailbox.");
    let Ok(address) = percent_encoding::percent_decode_str(segment).decode_utf8() else { return Err(denied()) };
    let snap = snapshot(state).await?;
    let Some(id) = snap.account_for_address(&address).filter(|id| snap.can_open(actor.id, *id)) else {
        tracing::info!(user = %actor.primary_address, "web mail: another mailbox refused");
        return Err(denied());
    };
    match state.store.account(id).await {
        Ok(a) => Ok(a),
        Err(ex_store::Error::NotFound) => Err(denied()),
        Err(e) => Err(crate::api::store_error(e)),
    }
}

/// May `actor` still open the mailbox? (An open event stream asks again and again.) A directory that cannot be read
/// is not a refusal.
pub(crate) async fn may_open(state: &AppState, actor: i64, mailbox: i64) -> bool {
    actor == mailbox || ex_http::directory(state).snapshot().await.map_or(true, |s| s.can_open(actor, mailbox))
}

/// Refuses what would go out as the mailbox itself, unless `actor` owns it or has SendAs on it.
pub(crate) async fn require_send_as(state: &AppState, actor: &Account, mailbox: &Account) -> Result<(), Response> {
    if actor.id == mailbox.id {
        return Ok(());
    }
    match snapshot(state).await?.send_permission(actor.id, &mailbox.primary_address) {
        SendPermission::Own | SendPermission::SendAs => Ok(()),
        SendPermission::SendOnBehalf | SendPermission::Denied => Err(error(StatusCode::FORBIDDEN, "ErrorSendAsDenied", "You don't have permission to send as this mailbox.")),
    }
}

/// `GET /mail/api/v1/mailboxes`: the other mailboxes the signed-in user has FullAccess to, by name.
pub(crate) async fn list(state: &AppState, actor: &Account) -> Response {
    let snap = match snapshot(state).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mut v: Vec<(String, String)> = snap
        .accessible_mailboxes(actor.id)
        .into_iter()
        .filter(|(_, a)| a.full_access)
        .filter_map(|(id, _)| snap.account(id))
        .filter(|a| a.kind != AccountKind::Public)
        .map(|a| (a.display_name.clone(), a.address.clone()))
        .collect();
    v.sort_by_cached_key(|(name, mail)| (name.to_lowercase(), mail.clone()));
    let value: Vec<Value> = v.into_iter().map(|(name, mail)| json!({ "displayName": name, "mail": mail })).collect();
    ok_json(json!({ "value": value }))
}

/// `GET /mail/api/v1/sendAs`: the addresses the From field offers: the user's own and the mailboxes they have SendAs or
/// SendOnBehalf on.
/// Each entry has `kind`: `own`, `sendAs` or `sendOnBehalf`.
pub(crate) async fn send_addresses(state: &AppState, actor: &Account) -> Response {
    let snap = match snapshot(state).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mut v = vec![json!({ "displayName": actor.display_name, "mail": actor.primary_address, "kind": "own" })];
    let mut others: Vec<(String, String, &str)> = snap
        .accessible_mailboxes(actor.id)
        .into_iter()
        .filter(|(id, a)| *id != actor.id && (a.send_as || a.send_on_behalf))
        .filter_map(|(id, a)| snap.account(id).map(|x| (x, a)))
        .filter(|(x, _)| x.kind != AccountKind::Public)
        .map(|(x, a)| (x.display_name.clone(), x.address.clone(), if a.send_as { "sendAs" } else { "sendOnBehalf" }))
        .collect();
    others.sort_by_cached_key(|(name, mail, _)| (name.to_lowercase(), mail.clone()));
    v.extend(others.into_iter().map(|(name, mail, kind)| json!({ "displayName": name, "mail": mail, "kind": kind })));
    ok_json(json!({ "value": v }))
}
