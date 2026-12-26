//! The hook `Set-Mailbox -OldPassword -NewPassword` changes a password through. The password store and the sign-in
//! source of a mailbox belong to `ex-auth`, which depends on this crate, so it installs the function here.

use ex_store::Store;
use std::{future::Future, pin::Pin, sync::OnceLock};

/// `Ok` or the text of the cmdlet error (`SetMailbox.ChangePassword`).
pub type Changer = fn(Store, i64, String, String) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + Send>>;

static CHANGER: OnceLock<Changer> = OnceLock::new();

/// Installs the function; later calls change nothing.
pub fn install(changer: Changer) {
    let _ = CHANGER.set(changer);
}

pub const FAILED: &str =
    "Your password couldn't be changed. Make sure the old password you typed is correct and that the new password meets the minimum security requirements.";

pub(crate) async fn change(store: &Store, account_id: i64, old: &str, new: &str) -> Result<(), &'static str> {
    match CHANGER.get() {
        Some(f) => f(store.clone(), account_id, old.to_owned(), new.to_owned()).await,
        None => Err(FAILED),
    }
}
