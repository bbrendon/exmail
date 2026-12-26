//! A user's own password change (`Set-Mailbox -OldPassword -NewPassword`, OWA and ECP options).

use ex_store::Store;

/// The longest password accepted (client input is bounded before it is hashed).
const MAX_PASSWORD: usize = 256;

const INVALID_CREDENTIALS: &str = "The old password isn't correct. Please retype it. You have to type letters in passwords using the correct case.";
const INVALID_NEW_PASSWORD: &str = "The password you entered doesn't meet the minimum security requirements.";
use ex_directory::password::FAILED;

/// `SetMailbox.ChangePassword`: the old password checked first (`NetUserChangePassword`: 86 wrong old password, 2245 the
/// new one is refused). A mailbox that signs in against Active Directory cannot change its password here: the generic
/// failure.
pub async fn change_password(store: &Store, account_id: i64, old: &str, new: &str) -> Result<(), &'static str> {
    if old.chars().count() > MAX_PASSWORD {
        return Err(INVALID_CREDENTIALS);
    }
    if new.chars().count() > MAX_PASSWORD {
        return Err(INVALID_NEW_PASSWORD);
    }
    let setting = crate::auth_setting(store, account_id).await.map_err(|_| FAILED)?;
    let default = crate::ldap().map(|l| l.config().default_auth).unwrap_or_default();
    if crate::effective_source(setting.as_ref(), default) != ex_core::config::AuthSource::Local {
        return Err(FAILED);
    }
    let account = store.account(account_id).await.map_err(|_| FAILED)?;
    let Some(hash) = account.password_hash else { return Err(INVALID_CREDENTIALS) };
    let pw = old.to_owned();
    // Argon2 is slow on purpose: off the async workers.
    let ok = tokio::task::spawn_blocking(move || crate::verify_password(&pw, &hash)).await.unwrap_or(false);
    if !ok {
        return Err(INVALID_CREDENTIALS);
    }
    crate::set_password(store, account_id, new).await.map_err(|_| FAILED)?;
    tracing::info!(account_id, "mailbox password changed by its owner");
    Ok(())
}

/// Lets the `Set-Mailbox` cmdlet change passwords (idempotent).
pub fn install_password_changer() {
    ex_directory::password::install(|store, id, old, new| Box::pin(async move { change_password(&store, id, &old, &new).await }));
}
