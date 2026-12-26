//! Options → Accounts, General and the small pages: `GetAccountInformation`, `Get/SetCASMailbox`, themes, the subscription
//! pages, mobile devices, calendar processing and notification, text messaging, add-ins and sweep rules.
//!
//! exmail has no connected-accounts (POP/IMAP aggregation), social connectors, text messaging or Sweep, and no device list in
//! reach of OWA; those answer as the lab does for a user whose role assignments do not allow them
//! (`ErrorCode` 3, `Insufficient permissions.`) or with the empty list.

use crate::{
    Req,
    actions::Answer,
    options::{failure, success},
};
use ex_store::Account;
use serde_json::{Map, Value, json};

const VERSION: &str = "V2017_08_18";
const THEMES: &str = include_str!("data/options_themes.json");
const COUNTRIES: &str = include_str!("data/options_countries.json");
const TEXT_MESSAGING: &str = include_str!("data/options_text_messaging.json");

fn denied(members: Value) -> Answer {
    let mut o = failure(VERSION, 3, "Insufficient permissions.", false);
    if let (Some(m), Some(add)) = (o.as_object_mut(), members.as_object()) {
        m.extend(add.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    Answer::Json(o)
}

async fn stored(r: &Req, acct: &Account, key: &str) -> Map<String, Value> {
    match r.state.store.get_config(acct.id, key).await {
        Ok(Some(Value::Object(m))) => m,
        _ => Map::new(),
    }
}

/// The values `Set-CASMailbox` decides: never taken from what OWA's `SetCASMailbox` stored.
const SWITCHES: [&str; 3] = ["ActiveSyncEnabled", "MAPIEnabled", "OWAEnabled"];

/// The recorded values of a cmdlet object over which the user's changes lie (stored only: exmail has no behaviour for them).
async fn overlay_get(r: &Req, acct: &Account, key: &str, mut defaults: Value, version: &str) -> Answer {
    let keep = stored(r, acct, key).await;
    if let Some(m) = defaults.as_object_mut() {
        for (k, v) in keep {
            if m.contains_key(&k) && !SWITCHES.contains(&k.as_str()) {
                m.insert(k, v);
            }
        }
    }
    Answer::Json(success(version, json!({"Options": defaults})))
}

async fn overlay_set(r: &Req, acct: &Account, key: &str, defaults: &Value, req: &Value) -> Answer {
    let Some(o) = req.get("Options").and_then(Value::as_object) else {
        return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type Request");
    };
    let mut keep = stored(r, acct, key).await;
    let read = keep.clone();
    let given: Vec<&str> = o.keys().map(String::as_str).collect();
    for (k, v) in o {
        if defaults.get(k).is_some_and(|d| std::mem::discriminant(d) == std::mem::discriminant(v)) {
            keep.insert(k.clone(), v.clone());
        }
    }
    match r.state.store.save_config_object(acct.id, key, read, keep, ex_store::Shape::Record(&[]), &given).await {
        Ok(()) => Answer::Json(success(VERSION, json!({}))),
        Err(_) => Answer::Json(failure(VERSION, 0, "Unexpected error.", false)),
    }
}

async fn cas_defaults(r: &Req, acct: &Account) -> Value {
    // A read that fails has already failed the request (`disabled::refusal`).
    let sw = ex_directory::casmailbox::load(&r.state.store, acct.id).await.unwrap_or_default();
    let host = &r.state.config.hostname;
    json!({
        "ActiveSyncDebugLogging": false, "ActiveSyncSuppressReadReceipt": false, "ImapForceICalForCalendarRetrievalOption": false,
        "ImapSuppressReadReceipt": false, "PopForceICalForCalendarRetrievalOption": false, "PopSuppressReadReceipt": false,
        "ActiveSyncEnabled": sw.active_sync, "ExternalImapSettings": null, "ExternalPopSettings": null, "ExternalSmtpSettings": null, "ImapEnabled": true,
        "InternalImapSettings": format!("Server name: {host}\r\nPort: 993\r\nEncryption method: SSL"),
        "InternalPopSettings": format!("Server name: {host}\r\nPort: 995\r\nEncryption method: SSL"),
        "InternalSmtpSettings": null, "MAPIEnabled": sw.mapi, "OWAEnabled": sw.owa, "PopEnabled": true,
    })
}

fn calendar_processing_defaults() -> Value {
    json!({
        "AddAdditionalResponse": false, "AdditionalResponse": null, "AllBookInPolicy": true, "AllRequestInPolicy": false,
        "AllRequestOutOfPolicy": false, "AllowConflicts": false, "AllowRecurringMeetings": true, "AutomateProcessing": "AutoUpdate",
        "BookInPolicy": null, "BookingWindowInDays": 180, "ConflictPercentageAllowed": 0, "EnforceSchedulingHorizon": true,
        "MaximumConflictInstances": 0, "MaximumDurationInMinutes": 0, "RemoveForwardedMeetingNotifications": false,
        "RemoveOldMeetingMessages": true, "RequestInPolicy": null, "RequestOutOfPolicy": null, "ScheduleOnlyDuringWorkHours": false,
    })
}

fn calendar_notification_defaults() -> Value {
    json!({
        "CalendarUpdateNotification": false, "CalendarUpdateSendDuringWorkHour": false, "DailyAgendaNotification": false,
        "DailyAgendaNotificationSendTime": 480, "MeetingReminderNotification": false, "MeetingReminderSendDuringWorkHour": false, "NextDays": 1,
    })
}

fn quota(v: Option<u64>) -> Value {
    json!({"IsUnlimited": v.is_none(), "Value": v.unwrap_or(u64::MAX)})
}

/// `GetAccountInformationCommand`: `MailboxStatistics.StorageLimitStatus` (a nullable `StorageLimitStatus`, read from
/// `PidTagStorageLimitInformation`) becomes `NullableStorageLimitStatus`; no value is `NullStorageLimitStatus` (-1). The store
/// never sets that property (nothing in `Microsoft.Exchange.Server.Storage.*` writes it; the lab prints it empty above and
/// below the limits), so the answer is always -1 and the usage bar works out its state from the quotas and the size
/// (`MailboxPropertiesHelper.CalculateUsageState`), which is client side here.
const NULL_STORAGE_LIMIT_STATUS: i32 = -1;

/// `GetAccountInformation`: the name of the user, the mailbox quotas and the size used ("My account").
async fn account_information(r: &Req, acct: &Account) -> Answer {
    let own = r.state.store.mailbox_quotas(acct.id).await.ok();
    let defaults = r.state.store.database_defaults().await.ok();
    let used = r.state.store.usage(acct.id).await.map(|u| u.size);
    // The person attributes of the directory (`Get-User`), the ones `SetUser` writes.
    let env = crate::options_mailbox::env(r);
    let attrs = ex_directory::shell::user_attributes(&r.state.store, &env, acct.id).await.unwrap_or_default();
    let attr = |k: &str| attrs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str());
    let (first, last) = match (attr("FirstName"), attr("LastName")) {
        (None, None) => acct.display_name.split_once(' ').map_or((acct.display_name.as_str(), ""), |(f, l)| (f, l)),
        (f, l) => (f.unwrap_or(""), l.unwrap_or("")),
    };
    let text = |k: &str| json!(attr(k).unwrap_or(""));
    let (iw, ps, psr, defaults_in_use) = own.as_ref().map_or((None, None, None, true), |m| (m.issue_warning.0, m.prohibit_send.0, m.prohibit_send_receive.0, m.use_database_defaults));
    let db = |f: fn(&ex_store::DatabaseDefaults) -> Option<u64>| quota(defaults.as_ref().and_then(f));
    let info = json!({
        "City": text("City"), "CountryOrRegion": attr("CountryOrRegion"), "DisplayName": acct.display_name,
        "Fax": text("Fax"), "FirstName": first, "HomePhone": text("HomePhone"), "Initials": text("Initials"), "LastName": last,
        "MobilePhone": text("MobilePhone"), "Office": text("Office"), "Phone": text("Phone"), "PostalCode": text("PostalCode"),
        "StateOrProvince": text("StateOrProvince"), "StreetAddress": text("StreetAddress"),
        "CountryList": serde_json::from_str::<Value>(COUNTRIES).unwrap_or_default(), "ExternalPasswordChangeLink": null,
        "Mailbox": {"IssueWarningQuota": quota(iw), "ProhibitSendQuota": quota(ps), "ProhibitSendReceiveQuota": quota(psr), "UseDatabaseQuotaDefaults": defaults_in_use},
        "PasswordLinkType": "Internal",
        "Statistics": {
            "DatabaseIssueWarningQuota": db(|d| d.issue_warning.0), "DatabaseProhibitSendQuota": db(|d| d.prohibit_send.0),
            "DatabaseProhibitSendReceiveQuota": db(|d| d.prohibit_send_receive.0), "StorageLimitStatus": NULL_STORAGE_LIMIT_STATUS,
            "TotalItemSize": {"IsUnlimited": false, "Value": used.unwrap_or(0)},
        },
    });
    Answer::Json(success(VERSION, json!({"AccountInfo": info})))
}

/// `SetUserTheme`: a theme of the list (`base` is the default, stored as the empty id); the Office 365 call does not exist here.
pub(crate) async fn set_user_theme(r: &Req, acct: &Account, req: &Value) -> Answer {
    let id = req.pointer("/request/ThemeId").and_then(Value::as_str).unwrap_or("");
    let themes: Value = serde_json::from_str(THEMES).unwrap_or_default();
    let known = themes["Themes"].as_array().is_some_and(|t| t.iter().any(|x| x["FolderName"] == id));
    if !known || id.is_empty() {
        return Answer::Json(json!({"OwaSuccess": false, "O365Success": false}));
    }
    let stored_id = if id == "base" { "" } else { id };
    let ok = r.state.store.set_config(acct.id, "owa.theme", Some(&json!(stored_id))).await.is_ok();
    Answer::Json(json!({"OwaSuccess": ok, "O365Success": false}))
}

/// The theme the user chose, for `UserOptions.ThemeStorageId`.
pub(crate) async fn theme_storage_id(state: &ex_http::AppState, acct: &Account) -> Option<String> {
    state.store.get_config(acct.id, "owa.theme").await.ok().flatten().and_then(|v| v.as_str().map(str::to_owned))
}

pub(crate) async fn run(r: &Req, acct: &Account, action: &str, req: &Value) -> Option<Answer> {
    Some(match action {
        "GetAccountInformation" => account_information(r, acct).await,
        "GetThemes" => Answer::Json(serde_json::from_str(THEMES).unwrap_or_default()),
        "SetUserTheme" => set_user_theme(r, acct, req).await,
        "GetCASMailbox" => overlay_get(r, acct, "owa.casmailbox", cas_defaults(r, acct).await, VERSION).await,
        "GetCASMailbox2" if req.get("Options").is_some_and(Value::is_object) => overlay_get(r, acct, "owa.casmailbox", cas_defaults(r, acct).await, VERSION).await,
        "GetCASMailbox2" => Answer::Fault("OwaSerializationException", "Cannot deserialize object of type GetCASMailboxRequest"),
        "GetMailboxByIdentity" => crate::options_mailbox::get_mailbox_by_identity(r, acct, req).await,
        "SetMailbox" => crate::options_mailbox::set_mailbox(r, acct, req).await,
        "SetUser" => crate::options_mailbox::set_user(r, acct, req).await,
        "GetMailboxPermission" => crate::options_mailbox::get_mailbox_permission(r, acct, req).await,
        "SetCASMailbox" => overlay_set(r, acct, "owa.casmailbox", &cas_defaults(r, acct).await, req).await,
        "GetCalendarProcessing" => overlay_get(r, acct, "owa.calendar_processing", calendar_processing_defaults(), VERSION).await,
        "SetCalendarProcessing" => overlay_set(r, acct, "owa.calendar_processing", &calendar_processing_defaults(), req).await,
        "GetCalendarNotification" => overlay_get(r, acct, "owa.calendar_notification", calendar_notification_defaults(), VERSION).await,
        "SetCalendarNotification" => overlay_set(r, acct, "owa.calendar_notification", &calendar_notification_defaults(), req).await,
        // POP/IMAP aggregation, Connect (social) and the subscription cmdlets need roles a user of this server does not have.
        "GetPopSubscription" => denied(json!({"PopSubscription": null})),
        "GetImapSubscription" => denied(json!({"ImapSubscription": null})),
        "GetConnectedAccounts" => denied(json!({"ConnectedAccountsInformation": {"DefaultReplyAddress": null, "SendAddresses": null, "Subscriptions": null}})),
        "NewPopSubscription" | "SetPopSubscription" | "NewImapSubscription" | "SetImapSubscription" | "NewConnectSubscription" | "SetConnectSubscription"
        | "RemoveConnectSubscription" | "RemoveSubscription" | "NewSubscription" => denied(json!({})),
        "GetSubscription" => denied(json!({})),
        "GetSweepRules" => Answer::Json(json!({"Header": crate::options::header(VERSION), "Body": {"ResponseMessages": {"Items": [
            {"__type": "GetSweepRulesResponseMessage:#Exchange", "ResponseCode": "NoError", "ResponseClass": "Success", "SweepRulesForUser": []}]}}})),
        "GetMobileDeviceStatistics" => crate::mobile_actions::get_mobile_device_statistics(r, acct, req).await,
        "RemoveMobileDevice" => crate::mobile_actions::remove_mobile_device(r, acct, req).await,
        "ClearMobileDevice" => crate::mobile_actions::clear_mobile_device(r, acct, req).await,
        "GetTextMessagingAccount" => Answer::Json(success(VERSION, json!({"Data": serde_json::from_str::<Value>(TEXT_MESSAGING).unwrap_or_default()}))),
        // `GetAddIns` answers a JSON string holding the list (`"[]"`), as the lab does for a mailbox without add-ins.
        // `GetSendAddress` (Get-SendAddress): "Automatic" first, then the mailbox's primary address; no subscriptions send as others.
        "GetSendAddress" => Answer::Json(success(VERSION, json!({"SendAddressCollection": {"SendAddresses": [
            {"AddressId": "", "DisplayName": "Automatic"}, {"AddressId": acct.primary_address, "DisplayName": acct.primary_address}]}}))),
        "AddTrustedSender" => crate::options_mail::add_trusted_sender(r, acct, req).await,
        "GetAddIns" => Answer::Json(json!("[]")),
        _ => return None,
    })
}
