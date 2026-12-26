//! Web mail follows `OWAEnabled` (`Set-CASMailbox -OWAEnabled $false` turns it off for the mailbox).
//!
//! This is exmail's own decision: web mail is not part of Exchange, so there is no Exchange behaviour to port. It is a
//! web client on the mailbox, and an administrator who turns web access off means it too. Asked at sign-in and on every
//! request of an open session, for the signed-in user and for the other mailbox a request opens; a switch that cannot
//! be read refuses the request.

use crate::api::{error, store_error};
use axum::http::StatusCode;
use axum::response::Response;
use ex_http::AppState;

/// The error code the client knows the refusal by.
pub(crate) const CODE: &str = "ErrorWebAccessDisabled";
/// What the user reads (our own words).
pub(crate) const MESSAGE: &str = "Web access is turned off for this mailbox. Ask your administrator if you need it.";

pub(crate) async fn allowed(state: &AppState, account: i64) -> Result<bool, ex_store::Error> {
    Ok(ex_directory::casmailbox::load(&state.store, account).await?.owa)
}

pub(crate) fn refusal() -> Response {
    error(StatusCode::FORBIDDEN, CODE, MESSAGE)
}

pub(crate) async fn require(state: &AppState, account: i64) -> Result<(), Response> {
    match allowed(state, account).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(refusal()),
        Err(e) => Err(store_error(e)),
    }
}
