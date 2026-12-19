//! The directory snapshot Autodiscover reads: delegate (automapped) mailboxes and the public folder mailbox.

use ex_directory::{Directory, Snapshot};
use ex_http::AppState;
use std::sync::Arc;

/// The process-wide directory handle (`ex_http::directory`).
pub(crate) fn directory(state: &AppState) -> Directory {
    ex_http::directory(state)
}

pub(crate) async fn snapshot(state: &AppState) -> Option<Arc<Snapshot>> {
    match directory(state).snapshot().await {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::error!(error = %e, "directory unavailable");
            None
        }
    }
}

/// One `AlternateMailbox` of a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Delegate {
    pub display_name: String,
    pub smtp_address: String,
}

/// The mailboxes Outlook should open automatically for `user`: FullAccess grants with automapping on
/// (The `msExchDelegateListLink` of the user). Public folder mailboxes and the user's own are left out.
pub(crate) async fn delegates(state: &AppState, user: i64) -> Vec<Delegate> {
    let Some(snap) = snapshot(state).await else { return Vec::new() };
    let mut v: Vec<Delegate> = snap
        .automapped_mailboxes(user)
        .into_iter()
        .filter(|m| *m != user)
        .filter_map(|m| snap.account(m))
        .filter(|a| a.kind != ex_store::AccountKind::Public)
        .map(|a| Delegate { display_name: a.display_name.clone(), smtp_address: a.address.clone() })
        .collect();
    v.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()).then_with(|| a.smtp_address.cmp(&b.smtp_address)));
    v
}

/// The primary SMTP address of the public folder mailbox, when the organization has one.
pub(crate) async fn public_folder_smtp(state: &AppState) -> Option<String> {
    let id = state.store.public_account_id().await.ok().flatten()?;
    state.store.account(id).await.ok().map(|a| a.primary_address)
}
