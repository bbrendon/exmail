//! Options → the mailbox and account pages Exchange serves through ECP: `GetMailboxByIdentity` / `SetMailbox` (forwarding,
//! password change), `SetUser` (My account), `GetMailboxPermission` (folder tree of another mailbox) and `GetCASMailbox2`.
//!
//! Exchange runs them as option commands over cmdlets (`Services.Wcf.GetMailboxByIdentityCommand` -> `Get-Mailbox`,
//! `SetMailboxCommand` -> `Set-Mailbox`, `SetUserCommand` -> `Set-User`, `GetMailboxPermissionCommand` ->
//! `Get-MailboxPermission`) with the caller's role assignment policy. `CmdletRunner.CheckUserPermissions` refuses a
//! parameter outside the user's roles before the cmdlet runs (`OptionsActionError.PermissionDenied`, "Insufficient
//! permissions."); a cmdlet error is `CmdletError` with the cmdlet's text; anything thrown while the parameters are built is
//! a fault. The cmdlets are the directory's (`ex_directory::shell` `selfservice`), scoped to the caller's own mailbox as the
//! end-user roles are.

use crate::{
    Req,
    actions::Answer,
    options::{failure, success},
};
use ex_directory::shell::{self as dir, Env};
use ex_store::Account;
use serde_json::{Map, Value, json};

const VERSION: &str = "V2017_08_18";
const SERIALIZATION: &str = "OwaSerializationException";
const COUNTRIES: &str = include_str!("data/options_countries.json");
/// `OptionsActionError`
const CMDLET_ERROR: i32 = 2;
const PERMISSION_DENIED: i32 = 3;
const INSUFFICIENT_PERMISSIONS: &str = "Insufficient permissions.";
/// The longest password accepted (a bound on client input; AD's own limit is 256 characters).
const MAX_PASSWORD: usize = 256;

/// The shell environment of an OWA request (no device or rule back ends: these cmdlets need none).
pub(crate) fn env(r: &Req) -> Env {
    let config = &r.state.config;
    Env {
        hostname: config.hostname.clone(),
        domains: config.domains.clone(),
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
    }
}

fn missing(request: &str) -> Answer {
    Answer::FaultOwned(SERIALIZATION, format!("Cannot deserialize object of type {request}Request"))
}

fn cmdlet_error(message: &str) -> Answer {
    Answer::Json(failure(VERSION, CMDLET_ERROR, message, false))
}

/// The `RawIdentity` of an `Identity` member: `Ok(None)` when the member is `null`, `Err` when it is not an identity.
fn raw_identity(v: &Value) -> Result<Option<&str>, ()> {
    match v {
        Value::Null => Ok(None),
        Value::Object(o) => o.get("RawIdentity").and_then(Value::as_str).map(Some).ok_or(()),
        _ => Err(()),
    }
}

/// A tracked string member of an options data contract: absent (not modified), `null`, or a string.
fn tracked_str<'a>(o: &'a Map<String, Value>, name: &str) -> Result<Option<Option<&'a str>>, ()> {
    match o.get(name) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) => Ok(Some(Some(s.as_str()))),
        Some(_) => Err(()),
    }
}

/// `GetMailboxByIdentityCommand`: `Get-Mailbox -Identity <identity or the caller> -ResultSize 1`, answered as
/// `MailboxOptions` (the forwarding address without its prefix, `DeliverToMailboxAndForward`, the identity).
// The anti-spam check of
// `CreateTaskAndExecute` applies only to datacenter accounts (`AccountSettings` is null on premises).
pub(crate) async fn get_mailbox_by_identity(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(ident) = req.get("Identity") else { return missing("Identity") };
    let Ok(ident) = raw_identity(ident) else { return missing("Identity") };
    match dir::own_mailbox(&r.state.store, &env(r), acct.id, ident).await {
        Ok(m) => Answer::Json(success(VERSION, json!({"MailboxOptions": {
            "AddressString": m.forwarding_smtp_address,
            "DeliverToMailboxAndForward": m.deliver_to_mailbox_and_forward,
            "Identity": {"DisplayName": m.display_name, "RawIdentity": m.identity},
            "NewPassword": null,
            "OldPassword": null,
        }}))),
        Err(e) => cmdlet_error(&e.0),
    }
}

/// `SetMailboxCommand`: `Set-Mailbox -Identity <identity or the caller>` with the members the client changed:
/// `AddressString` as `-ForwardingSmtpAddress`, `DeliverToMailboxAndForward`, and `-OldPassword` / `-NewPassword` when
/// either is given.
pub(crate) async fn set_mailbox(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(m) = req.get("Mailbox").and_then(Value::as_object) else { return missing("SetMailbox") };
    let ident = match m.get("Identity").map(raw_identity) {
        None => None,
        Some(Ok(i)) => i,
        Some(Err(())) => return missing("SetMailbox"),
    };
    let (Ok(old), Ok(new), Ok(address)) = (tracked_str(m, "OldPassword"), tracked_str(m, "NewPassword"), tracked_str(m, "AddressString")) else {
        return missing("SetMailbox");
    };
    let deliver = match m.get("DeliverToMailboxAndForward") {
        None => None,
        Some(v) => match v.as_bool() {
            Some(b) => Some(b),
            None => return missing("SetMailbox"),
        },
    };
    let blank = |v: Option<Option<&str>>| v.flatten().is_none_or(|s| s.trim().is_empty());
    let (old, new) = if !blank(old) || !blank(new) {
        (old.flatten(), new.flatten())
    } else {
        // `SetRemainingModifiedTaskParameters` gives a modified blank password to the `SecureString` parameter as a string.
        if old.flatten().is_some() || new.flatten().is_some() {
            return Answer::Fault("ArgumentException", "Object of type 'System.String' cannot be converted to type 'System.Security.SecureString'.");
        }
        (None, None)
    };
    // `ProxyAddress.Parse` of an empty address is no address (`$null`).
    let forwarding = address.map(|a| a.filter(|a| !a.is_empty()));
    let store = &r.state.store;
    let env = env(r);
    let target = match dir::own_mailbox(store, &env, acct.id, ident).await {
        Ok(t) => t,
        Err(e) => return cmdlet_error(&e.0),
    };
    let (has_old, has_new) = (old.is_some_and(|p| !p.is_empty()), new.is_some_and(|p| !p.is_empty()));
    if has_old != has_new {
        return cmdlet_error("In order to change a password both the OldPassword and NewPassword parameters are required.");
    }
    if let (Some(old), Some(new), true) = (old, new, has_old)
        && let Err(text) = change_password(r, target.id, old, new).await
    {
        return cmdlet_error(text);
    }
    if (forwarding.is_some() || deliver.is_some())
        && let Err(e) = dir::set_forwarding(store, &env, target.id, forwarding, deliver).await
    {
        return cmdlet_error(&e.0);
    }
    Answer::Json(success(VERSION, json!({})))
}

const CHANGE_PASSWORD_INVALID_CREDENTIALS: &str = "The old password isn't correct. Please retype it. You have to type letters in passwords using the correct case.";
const CHANGE_PASSWORD_INVALID_NEW_PASSWORD: &str = "The password you entered doesn't meet the minimum security requirements.";
const CHANGE_PASSWORD_FAILED: &str =
    "Your password couldn't be changed. Make sure the old password you typed is correct and that the new password meets the minimum security requirements.";

/// `SetMailbox.ChangePassword`: the user's own password change, the old one checked first (`NetUserChangePassword`). A
/// mailbox that signs in against Active Directory cannot change its password here: the generic failure.
async fn change_password(r: &Req, account_id: i64, old: &str, new: &str) -> Result<(), &'static str> {
    if old.chars().count() > MAX_PASSWORD {
        return Err(CHANGE_PASSWORD_INVALID_CREDENTIALS);
    }
    if new.chars().count() > MAX_PASSWORD {
        return Err(CHANGE_PASSWORD_INVALID_NEW_PASSWORD);
    }
    let store = &r.state.store;
    let setting = ex_auth::auth_setting(store, account_id).await.map_err(|_| CHANGE_PASSWORD_FAILED)?;
    let default = ex_auth::ldap().map(|l| l.config().default_auth).unwrap_or_default();
    if ex_auth::effective_source(setting.as_ref(), default) != ex_core::config::AuthSource::Local {
        return Err(CHANGE_PASSWORD_FAILED);
    }
    let account = store.account(account_id).await.map_err(|_| CHANGE_PASSWORD_FAILED)?;
    let Some(hash) = account.password_hash else { return Err(CHANGE_PASSWORD_INVALID_CREDENTIALS) };
    let pw = old.to_owned();
    // Argon2 is slow on purpose: off the async workers.
    let ok = tokio::task::spawn_blocking(move || ex_auth::verify_password(&pw, &hash)).await.unwrap_or(false);
    if !ok {
        return Err(CHANGE_PASSWORD_INVALID_CREDENTIALS);
    }
    ex_auth::set_password(store, account_id, new).await.map_err(|_| CHANGE_PASSWORD_FAILED)?;
    tracing::info!(account_id, "mailbox password changed by its owner (OWA options)");
    Ok(())
}

/// `CountryInfo.Parse`: the ISO 3166 two-letter name or the friendly name; the stored value is the two-letter name.
fn country(name: &str) -> Result<String, Answer> {
    if name.is_empty() {
        return Err(Answer::Fault("ArgumentNullException", "Value cannot be null.\r\nParameter name: name"));
    }
    let list: Value = serde_json::from_str(COUNTRIES).unwrap_or_default();
    let found = list.as_array().into_iter().flatten().find(|c| c["Name"].as_str() == Some(name) || c["LocalizedDisplayName"].as_str() == Some(name));
    match found.and_then(|c| c["Name"].as_str()) {
        Some(n) => Ok(n.to_owned()),
        None => Err(Answer::FaultOwned(
            "InvalidCountryOrRegionException",
            format!("The ISO-3166 2-letter country/region code or friendly name \"{name}\" does not represent a country/region."),
        )),
    }
}

/// `SetUserCommand`: `Set-User -Identity <the caller>` with the members of `SetUserData` the client changed.
pub(crate) async fn set_user(r: &Req, acct: &Account, req: &Value) -> Answer {
    const MEMBERS: [&str; 14] = [
        "City", "CountryOrRegion", "DisplayName", "Fax", "FirstName", "HomePhone", "Initials", "LastName", "MobilePhone", "Office", "Phone", "PostalCode",
        "StateOrProvince", "StreetAddress",
    ];
    let Some(u) = req.get("User").and_then(Value::as_object) else { return missing("SetUser") };
    let mut changes: Vec<(&str, Option<String>)> = Vec::new();
    for name in MEMBERS {
        match tracked_str(u, name) {
            Err(()) => return missing("SetUser"),
            Ok(None) => {}
            Ok(Some(v)) => changes.push((name, v.map(str::to_owned))),
        }
    }
    if let Some((_, Some(c))) = changes.iter_mut().find(|(n, _)| *n == "CountryOrRegion") {
        match country(c) {
            Ok(n) => *c = n,
            Err(a) => return a,
        }
    }
    if changes.iter().any(|(n, _)| !dir::CONTACT_PROPS.contains(n)) {
        return Answer::Json(failure(VERSION, PERMISSION_DENIED, INSUFFICIENT_PERMISSIONS, false));
    }
    let changes: Vec<(&str, Option<&str>)> = changes.iter().map(|(n, v)| (*n, v.as_deref())).collect();
    match dir::set_contact_info(&r.state.store, &env(r), acct.id, &changes).await {
        Ok(()) => Answer::Json(success(VERSION, json!({}))),
        Err(e) => cmdlet_error(&e.0),
    }
}

/// `GetMailboxPermissionCommand`: `Get-MailboxPermission -Identity <the mailbox> -User <User or the caller>`; the answer is
/// the rights of the first entry, and the mailbox's `RecipientTypeDetails` value. It is not an options command: no
/// `OptionsResponseBase`, and the task's errors only leave the list empty.
pub(crate) async fn get_mailbox_permission(r: &Req, acct: &Account, req: &Value) -> Answer {
    let user = match req.get("User") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return missing("GetMailboxPermission"),
    };
    let env = env(r);
    let store = &r.state.store;
    let details = dir::own_mailbox(store, &env, acct.id, None).await.map(|m| m.recipient_type_details).unwrap_or("UserMailbox");
    // The accessing user himself when `User` is not given (on his own mailbox only `NT AUTHORITY\SELF` holds rights).
    let user = user.unwrap_or(&acct.primary_address);
    let rights = dir::mailbox_rights_of(store, &env, acct.id, user).await.unwrap_or_default();
    let details = match details {
        "SharedMailbox" => 4,
        "RoomMailbox" => 0x10,
        "EquipmentMailbox" => 0x20,
        _ => 1,
    };
    Answer::Json(json!({"Permission": {"AccessRights": rights, "RecipientTypeDetails": details}}))
}
