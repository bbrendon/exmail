//! The small `bool` settings actions of the OWA client that change the mailbox's user options or the client's own lists:
//! `SetTimeZone`, `SetUserLocale`, `SetTheme`, `SetLayoutSettings` and `SetFolderMruConfiguration` / `GetFolderMruConfiguration`
//! (`Microsoft.Exchange.Clients.Owa2.Server.Core.ServiceCommands`). Their answer is the bare JSON boolean of the command.
//!
//! The options live where the options pages keep them: the time zone and the date and time formats in the mailbox options of
//! `OWA.UserOptions` (`regional.rs`), the culture as an account setting, the layout members in the account setting
//! `owa.layout_options` that `GetOwaUserConfiguration`'s `UserOptions` takes over ([`apply_layout`]).

use crate::{Req, actions::Answer, regional};
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Map, Value, json};

pub const LAYOUT_KEY: &str = "owa.layout_options";
const MRU_KEY: &str = "owa.folder_mru";
const OTHER_MAILBOX_KEY: &str = "owa.other_mailboxes";
/// The members of `TargetFolderMruConfiguration` that are kept (`TargetFolderMRUEntry`s of one user).
const MRU_MAX: usize = 100;

fn boolean(v: bool) -> Answer {
    Answer::Json(json!(v))
}

/// `SetTimeZone`: `UserOptionsType.Commit` of `TimeZone`. A name that is not a time zone is stored as the default (empty, the
/// mailbox's UTC default here) by `ValidateTimeZoneCallback`; the answer is always `true`.
pub async fn set_time_zone(r: &Req, acct: &Account, req: &Value) -> Answer {
    let zone = req["timezone"].as_str().filter(|z| regional::valid_time_zone(z)).unwrap_or("");
    if ex_ews::set_mailbox_options(&r.state.store, acct.id, &[("timezone", "String", zone)]).await.is_err() {
        return store_error();
    }
    boolean(true)
}

/// `SetUserLocale`: a culture of the client becomes the user's language and the date and time formats become that culture's
/// defaults; the `mkt` and `UpdatedUserSettings` cookies follow. An unknown or unsupported culture answers `false`. With
/// `localizeFolders` the command (as written) answers `false` after the same writes, since its `result` is never set there.
pub async fn set_user_locale(r: &Req, acct: &Account, req: &Value) -> Answer {
    let name = req["userLocale"].as_str().unwrap_or_default().trim();
    let culture = match r.state.config.owa.client_dir.as_deref() {
        Some(dir) if !regional::supported_cultures(dir).is_empty() => regional::find_culture(dir, name).map(|c| c.name),
        // Without the client's culture files only the shape of a culture name can be checked.
        _ => (!name.is_empty() && name.len() <= 20 && name.split('-').all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))).then(|| name.to_owned()),
    };
    let Some(culture) = culture else { return boolean(false) };
    if r.state.store.set_config(acct.id, regional::CULTURE_KEY, Some(&json!(culture))).await.is_err() {
        return store_error();
    }
    let (date, time) = crate::options_regional::culture_patterns(&r.state, &culture);
    if ex_ews::set_mailbox_options(&r.state.store, acct.id, &[("dateformat", "String", &date), ("timeformat", "String", &time)]).await.is_err() {
        return store_error();
    }
    if req["localizeFolders"] == true {
        return boolean(false);
    }
    Answer::JsonCookies(json!(true), vec![format!("mkt={culture}; path=/"), "UpdatedUserSettings=32; path=/".to_owned()])
}

/// `SetTheme(theme)` is `SetUserTheme` with the theme id; its answer is the `OwaSuccess` of that.
pub async fn set_theme(r: &Req, acct: &Account, req: &Value) -> Answer {
    let inner = json!({"request": {"ThemeId": req["theme"].as_str().unwrap_or_default(), "SkipO365Call": false}});
    match crate::options_account::set_user_theme(r, acct, &inner).await {
        Answer::Json(v) => boolean(v["OwaSuccess"] == true),
        other => other,
    }
}

/// `ConversationSortOrder` names (`Data.Storage.Management.ConversationSortOrder`); `Enum.Parse` refuses any other.
const SORT_ORDERS: &[&str] = &["Chronological", "Tree", "NewestOnTop", "NewestOnBottom", "ChronologicalNewestOnTop", "ChronologicalNewestOnBottom", "TreeNewestOnBottom"];

/// `SetLayoutSettings`: the eight list and reading pane options of the layout menu replace the stored ones (a member the request
/// leaves out is its type's default, as the data contract deserialises it).
pub async fn set_layout_settings(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(s) = req["layoutSettings"].as_object() else {
        return Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object.");
    };
    let flag = |k: &str| json!(s.get(k).and_then(Value::as_bool).unwrap_or(false));
    let order = s.get("ConversationSortOrder").and_then(Value::as_str).unwrap_or_default();
    // A value `Enum.Parse` cannot read fails the request's deserialisation.
    if !SORT_ORDERS.iter().any(|o| o.eq_ignore_ascii_case(order)) {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type LayoutSettingsType");
    }
    let mut m = Map::new();
    for k in ["ShowSenderOnTopInListView", "ShowPreviewTextInListView", "ShowUpNext", "ShowInferenceUiElements", "HideDeletedItems"] {
        m.insert(k.into(), flag(k));
    }
    m.insert("ConversationSortOrder".into(), json!(SORT_ORDERS.iter().find(|o| o.eq_ignore_ascii_case(order)).copied().unwrap_or_default()));
    m.insert("GlobalReadingPanePosition".into(), json!(s.get("GlobalReadingPanePosition").and_then(Value::as_i64).unwrap_or(0).clamp(0, 2)));
    m.insert("ShowReadingPaneOnFirstLoad".into(), flag("ShowFirstMessageOnSignIn"));
    if r.state.store.set_config(acct.id, LAYOUT_KEY, Some(&Value::Object(m))).await.is_err() {
        return store_error();
    }
    boolean(true)
}

/// The layout members over `UserOptions` (`GetOwaUserConfiguration`).
pub(crate) async fn apply_layout(state: &AppState, acct: &Account, u: &mut Value) {
    if let (Ok(Some(Value::Object(over))), Some(m)) = (state.store.get_config(acct.id, LAYOUT_KEY).await, u.as_object_mut()) {
        for (k, v) in over {
            if m.contains_key(&k) {
                m.insert(k, v);
            }
        }
    }
}

/// `GetFolderMruConfiguration`: the folders the user moved or copied to last, as EWS folder ids, newest first as the client
/// saved them.
pub async fn get_folder_mru(state: &AppState, acct: &Account) -> Value {
    let list = match state.store.get_config(acct.id, MRU_KEY).await {
        Ok(Some(Value::Array(a))) => a,
        _ => Vec::new(),
    };
    json!({"FolderMruEntries": list.iter().filter_map(Value::as_str).map(|id| json!({"EwsFolderIdEntry": id})).collect::<Vec<_>>()})
}

/// `SetFolderMruConfiguration`: saves the entries; none at all is `false`, nothing saved.
pub async fn set_folder_mru(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(entries) = req["folderMruConfiguration"]["FolderMruEntries"].as_array().filter(|e| !e.is_empty()) else { return boolean(false) };
    // The client's list is short; a bound keeps a hostile one from filling the settings.
    let ids: Vec<Value> = entries.iter().take(MRU_MAX).filter_map(|e| e["EwsFolderIdEntry"].as_str()).filter(|i| i.len() <= 512).map(|i| json!(i)).collect();
    if r.state.store.set_config(acct.id, MRU_KEY, Some(&Value::Array(ids))).await.is_err() {
        return store_error();
    }
    boolean(true)
}

/// `SetNotificationSettings`: commits the reminder and new-item notification options to `OWA.UserOptions`; always `true`.
pub async fn set_notification_settings(r: &Req, acct: &Account, req: &Value) -> Answer {
    let body = &req["settings"]["Body"];
    if !body.is_object() {
        return Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object.");
    }
    let flag = |k: &str| body[k].as_bool().unwrap_or(false).to_string();
    // `NewItemNotify` is a set of flags (sound, message, desktop alert, mouse pointer); anything else keeps the default.
    let notify = body["NewItemNotify"].as_i64().filter(|n| (0..=15).contains(n)).unwrap_or(15).to_string();
    let entries = [("enablereminders", "Boolean", flag("EnableReminders")), ("enableremindersound", "Boolean", flag("EnableReminderSound")), ("newitemnotify", "Integer32", notify)];
    let refs: Vec<(&str, &str, &str)> = entries.iter().map(|(a, b, c)| (*a, *b, c.as_str())).collect();
    if ex_ews::set_mailbox_options(&r.state.store, acct.id, &refs).await.is_err() {
        return store_error();
    }
    boolean(true)
}

/// The notification options as the page reads them (`UserOptions`).
pub(crate) async fn apply_notifications(state: &AppState, acct: &Account, u: &mut Value) {
    let Some(m) = u.as_object_mut() else { return };
    for (opt, key, int) in [("enablereminders", "EnableReminders", false), ("enableremindersound", "EnableReminderSound", false), ("newitemnotify", "NewItemNotify", true)] {
        if let Some(v) = ex_ews::mailbox_option(&state.store, acct.id, opt).await {
            let parsed = if int { v.parse::<i64>().ok().map(Value::from) } else { match v.to_ascii_lowercase().as_str() { "true" => Some(Value::from(true)), "false" => Some(Value::from(false)), _ => None } };
            if let Some(p) = parsed {
                m.insert(key.into(), p);
            }
        }
    }
}

/// `GetOtherMailboxConfiguration`: the mailboxes the user opened in addition to their own (`OWA.OtherMailbox` entries).
pub async fn get_other_mailbox_configuration(state: &AppState, acct: &Account) -> Value {
    json!({"OtherMailboxEntries": other_mailboxes(state, acct).await})
}

async fn other_mailboxes(state: &AppState, acct: &Account) -> Vec<Value> {
    match state.store.get_config(acct.id, OTHER_MAILBOX_KEY).await {
        Ok(Some(Value::Array(a))) => a,
        _ => Vec::new(),
    }
}

/// The most mailboxes of one user's list that are kept (bounds a hostile client).
const OTHER_MAILBOX_MAX: usize = 100;

/// `AddSharedFolders`: adds a mailbox to the user's list. A blank address is `false`; the address must belong to a recipient
/// that is not the user themselves; one already in the list is not added twice. The answer is `true`.
pub async fn add_shared_folders(r: &Req, acct: &Account, req: &Value) -> Answer {
    let address = req["primarySMTPAddress"].as_str().unwrap_or_default();
    if address.trim().is_empty() {
        return boolean(false);
    }
    // `SmtpAddress.Parse` and the `FindByProxyAddress` result used without a check: a bad address or an unknown recipient is an exception.
    if !address.contains('@') || address.len() > 320 || address.chars().any(char::is_whitespace) {
        return Answer::Fault("FormatException", "The address is invalid.");
    }
    let Ok(Some(other)) = r.state.store.account_by_address(&address.to_ascii_lowercase()).await else {
        return Answer::Fault("NullReferenceException", "Object reference not set to an instance of an object.");
    };
    if other.id == acct.id {
        return Answer::Fault("OwaInvalidOperationException", "Cannot open own folder");
    }
    let list = other_mailboxes(&r.state, acct).await;
    if !list.iter().any(|e| e["PrincipalSMTPAddress"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(address))) && list.len() < OTHER_MAILBOX_MAX {
        let name = req["displayName"].as_str().unwrap_or_default().chars().take(256).collect::<String>();
        let entry = json!({"DisplayName": name, "PrincipalSMTPAddress": address});
        let added = r.state.store.update_config(acct.id, OTHER_MAILBOX_KEY, |current| {
            let mut list = current.and_then(|v| v.as_array().cloned()).unwrap_or_default();
            if !list.iter().any(|e| e["PrincipalSMTPAddress"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(address))) && list.len() < OTHER_MAILBOX_MAX {
                list.push(entry);
            }
            Ok(Some(Some(Value::Array(list))))
        });
        if added.await.is_err() {
            return store_error();
        }
    }
    boolean(true)
}

/// `RemoveSharedFolders`: removes a mailbox from the user's list; a blank address is `false`, anything else `true`.
pub async fn remove_shared_folders(r: &Req, acct: &Account, req: &Value) -> Answer {
    let address = req["primarySMTPAddress"].as_str().unwrap_or_default();
    if address.trim().is_empty() {
        return boolean(false);
    }
    let removed = r.state.store.update_config(acct.id, OTHER_MAILBOX_KEY, |current| {
        let Some(mut list) = current.and_then(|v| v.as_array().cloned()) else { return Ok(None) };
        let before = list.len();
        list.retain(|e| !e["PrincipalSMTPAddress"].as_str().is_some_and(|a| a.eq_ignore_ascii_case(address)));
        Ok((list.len() != before).then_some(Some(Value::Array(list))))
    });
    if removed.await.is_err() {
        return store_error();
    }
    boolean(true)
}

fn store_error() -> Answer {
    Answer::Fault("ErrorInternalServerError", "An internal server error occurred. Try again later.")
}
