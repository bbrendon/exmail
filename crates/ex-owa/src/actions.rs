//! The actions of `OWAService` that have no EWS equivalent (`Microsoft.Exchange.Clients.Owa2.Server.Core`,
//! `ServiceCommands/*`), answered the way Exchange 2016 does. The shapes were recorded from a real server and checked
//! against the data contracts; values that depend on the mailbox are computed here, fixed ones are literals.
//!
//! Answers are bare objects (no `<Action>Result` wrapper): `OWAService` returns the data contract itself.

use crate::{Req, boot, service};
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Value, json};

/// The Windows time zones OWA offers (`GetTimeZone` with `needTimeZoneList`): `Name` is the display name, `Value`
/// the time zone key name.
const TIME_ZONES: &str = include_str!("data/timezones.json");

/// A native action's answer. `Fault` is `(ExceptionName, FaultMessage)` of an HTTP 500 body.
pub enum Answer {
    Json(Value),
    /// A JSON answer that also sets cookies (`Set-Cookie` values as `name=value; path=/`).
    JsonCookies(Value, Vec<String>),
    Fault(&'static str, &'static str),
    /// A fault whose message is built from the request (`DataValidationException` of an option).
    FaultOwned(&'static str, String),
    /// A successful JSON answer without a body (`GetUserVoiceData`).
    Empty,
}

/// What the mailbox's `UserOptions` say; the defaults of a fresh mailbox come from the configuration template.
pub(crate) async fn user_options(r: &Req, acct: &Account) -> Value {
    boot::owa_user_configuration(&r.state, acct, boot::is_public_logon(r)).await["UserOptions"].clone()
}

/// The time zones OWA offers: (display name, Windows key name).
pub fn time_zones() -> Vec<(String, String)> {
    let list: Vec<Value> = serde_json::from_str(TIME_ZONES).unwrap_or_default();
    list.iter().filter_map(|z| Some((z["Name"].as_str()?.to_owned(), z["Value"].as_str()?.to_owned()))).collect()
}

pub(crate) fn time_zone_display_name(key: &str) -> String {
    let list: Vec<Value> = serde_json::from_str(TIME_ZONES).unwrap_or_default();
    list.iter().find(|z| z["Value"] == key).and_then(|z| z["Name"].as_str()).unwrap_or(key).to_owned()
}

/// `GetTimeZone(needTimeZoneList)`: the user's time zone and, on request, the list to choose from.
fn get_time_zone(need_list: bool, current: &str) -> Value {
    let list: Value = if need_list { serde_json::from_str(TIME_ZONES).unwrap_or(Value::Null) } else { Value::Null };
    json!({"CurrentTimeZone": current, "TimeZoneList": list})
}

/// A name-based GUID for an address list (exmail has no AD object to take the `ObjectGuid` from).
pub(crate) fn address_list_guid(name: &str) -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(format!("exmail-address-list:{name}").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&h[..16]);
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x = |r: std::ops::Range<usize>| b[r].iter().map(|v| format!("{v:02x}")).collect::<String>();
    format!("{}-{}-{}-{}-{}", x(0..4), x(4..6), x(6..8), x(8..10), x(10..16))
}

/// The folder ids of the default folders as `FolderId` objects.
pub(crate) async fn default_folder_ids(state: &AppState, acct: &Account, names: &[&str]) -> Vec<Value> {
    default_ids(state, acct, names).await
}

async fn default_ids(state: &AppState, acct: &Account, names: &[&str]) -> Vec<Value> {
    let cfg = boot::owa_user_configuration(state, acct, false).await;
    let ids = &cfg["SessionSettings"]["DefaultFolderIds"];
    let all = &cfg["SessionSettings"]["DefaultFolderNames"];
    names
        .iter()
        .map(|n| {
            let i = all.as_array().and_then(|a| a.iter().position(|x| x == n));
            i.map_or(Value::Null, |i| ids[i].clone())
        })
        .collect()
}

/// `GetPeopleFilters`: "My Contacts" (priority 1), the visible contact folders of the mailbox and the address lists, in
/// `PeopleFilterComparer` order (`SortGroupPriority`, then name).
// The My Contacts search folder with priority 1 (read-only), the folders
// of ContactFoldersEnumerator(SkipHiddenFolders | SkipDeletedFolders) with PeopleFilterGroupPriorityManager.DetermineSortGroupPriority
// (Contacts 2, Quick Contacts 4, other folders 10), the address lists 1000.. (GetSortGroupPriority); `TotalCount` is never filled.
async fn get_people_filters(state: &AppState, acct: &Account) -> Value {
    let ids = ex_ews::EwsIds::new(acct);
    let fid = |f: &ex_store::Folder| json!({"__type": "FolderId:#Exchange", "Id": ids.folder(f.id), "ChangeKey": ids.folder_change_key(f.modseq)});
    // Lab: the folder id of an entry has no change key (its parent's has).
    let own_id = |f: &ex_store::Folder| json!({"__type": "FolderId:#Exchange", "Id": ids.folder(f.id)});
    let mut out: Vec<Value> = Vec::new();
    let all = state.store.folders_all(acct.id).await.unwrap_or_default();
    let deleted = all.iter().find(|f| f.role.0 == Some(ex_store::FolderRole::DeletedItems)).map(|f| f.id);
    let below_deleted = |f: &ex_store::Folder| {
        let mut p = f.parent_id;
        for _ in 0..64 {
            match p {
                Some(id) if Some(id) == deleted => return true,
                Some(id) => p = all.iter().find(|x| x.id == id).and_then(|x| x.parent_id),
                None => return false,
            }
        }
        true
    };
    let parent_of = |f: &ex_store::Folder| f.parent_id.and_then(|p| all.iter().find(|x| x.id == p)).map_or(Value::Null, fid);
    if let Some(m) = all.iter().find(|f| f.special.as_deref() == Some("mycontacts")) {
        out.push(json!({"DisplayName": "My Contacts", "FolderId": own_id(m), "IsReadOnly": true, "ParentFolderId": parent_of(m), "SortGroupPriority": 1, "TotalCount": 0}));
    }
    for f in all.iter().filter(|f| f.folder_class.to_ascii_lowercase().starts_with("ipf.contact") && !f.deleted && !f.hidden && f.special.is_none() && !below_deleted(f)) {
        // `DetermineSortGroupPriority`: the stored priority (version 2) wins; else Contacts is 2, any other folder 10, and the
        // answer is stored on the folder.
        let prio = match crate::people_actions::stored_priority(state, acct, f.id).await {
            Some(p) => p,
            None => {
                let p = if f.role.0 == Some(ex_store::FolderRole::Contacts) { 2 } else { 10 };
                crate::people_actions::store_priority(state, acct, f.id, p).await;
                p
            }
        };
        out.push(json!({"DisplayName": f.display_name, "FolderId": own_id(f), "IsReadOnly": false, "ParentFolderId": parent_of(f), "SortGroupPriority": prio, "TotalCount": 0}));
    }
    // `AddressLists`: the global address list first, then the rooms list and the canned lists.
    for (name, prio) in [
        ("Default Global Address List", 1000),
        ("All Rooms", 1001),
        ("All Users", 1002),
        ("All Distribution Lists", 1003),
        ("All Contacts", 1004),
        ("Public Folders", 1010),
    ] {
        out.push(json!({
            "DisplayName": name, "FolderId": {"__type": "AddressListId:#Exchange", "Id": address_list_guid(name)},
            "IsReadOnly": true, "ParentFolderId": null, "SortGroupPriority": prio, "TotalCount": 0
        }));
    }
    out.sort_by(|a, b| {
        a["SortGroupPriority"].as_i64().cmp(&b["SortGroupPriority"].as_i64()).then_with(|| {
            a["DisplayName"].as_str().unwrap_or("").to_lowercase().cmp(&b["DisplayName"].as_str().unwrap_or("").to_lowercase())
        })
    });
    Value::Array(out)
}

/// `GetMasterCategoryList`: the user's categories (from the configuration) and the six default ones.
fn get_master_category_list(cfg: &Value) -> Value {
    json!({
        "ResponseCode": "NoError", "ResponseClass": "Success", "ErrorCode": 0, "WasSuccessful": true,
        "DefaultList": [
            {"Name": "Red category", "Color": 0}, {"Name": "Orange category", "Color": 1}, {"Name": "Yellow category", "Color": 3},
            {"Name": "Green category", "Color": 4}, {"Name": "Blue category", "Color": 7}, {"Name": "Purple category", "Color": 8}],
        "MasterList": cfg["MasterCategoryList"]["MasterList"]
    })
}

/// `GetOptionSummary`: the few options the settings summary shows.
fn get_option_summary(opts: &Value, signature: Value) -> Value {
    json!({
        "AlwaysShowBcc": opts["AlwaysShowBcc"], "AlwaysShowFrom": opts["AlwaysShowFrom"], "Oof": false,
        "ShowInferenceUiElements": opts["ShowInferenceUiElements"], "ShowPreviewTextInListView": opts["ShowPreviewTextInListView"],
        "ShowSenderOnTopInListView": opts["ShowSenderOnTopInListView"],
        // `GetOptionSummary`: the block is `GetEmailSignature.GetSetting` (the mobile members and the desktop text).
        "Signature": signature,
        "TimeZone": time_zone_display_name(opts["TimeZone"].as_str().unwrap_or("UTC"))
    })
}

/// 100-ns ticks since 0001-01-01 of an ISO 8601 UTC time, as `ExDateTime.UtcTicks`.
fn utc_ticks(iso: &str) -> Option<i64> {
    // `YYYY-MM-DDTHH:MM:SS[.fff]Z`
    let (date, time) = iso.trim_end_matches('Z').split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let mut t = hms.split(':').map(|p| p.parse::<i64>());
    let (hh, mm, ss) = (t.next()?.ok()?, t.next()?.ok()?, t.next()?.ok()?);
    // days from civil (proleptic Gregorian) to 1970-01-01
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hh * 3600 + mm * 60 + ss;
    let frac_ticks = format!("{frac:0<7}")[..7].parse::<i64>().ok()?;
    Some((secs + 62_135_596_800) * 10_000_000 + frac_ticks)
}

fn now_ticks() -> i64 {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (d.as_secs() as i64 + 62_135_596_800) * 10_000_000 + i64::from(d.subsec_nanos() / 100)
}

/// `GetFolderChangeDigest` (`Microsoft.Exchange.Services.Wcf.GetFolderChangeDigest`): per folder, how many unread
/// items arrived after the client's watermark, who from, and the new watermark (the receive time of the newest item).
async fn get_folder_change_digest(state: &AppState, acct: &Account, req: &Value) -> Result<Value, (&'static str, &'static str)> {
    const INVALID: (&str, &str) = ("ErrorInvalidArgument", "The request is invalid.");
    let max_senders = req["MaxSendersCount"].as_i64().unwrap_or(0);
    let folders = req["Folders"].as_array().filter(|f| !f.is_empty()).ok_or(INVALID)?;
    if !(0..=20).contains(&max_senders) {
        return Err(INVALID);
    }
    let mut out = Vec::new();
    for f in folders {
        let watermark = f["Watermark"].as_str().filter(|w| !w.is_empty());
        let last: i64 = watermark.and_then(|w| w.parse().ok()).unwrap_or(0);
        let base = f.pointer("/FolderId/BaseFolderId").cloned();
        // Without a folder id the view type names the folder (`folderViewMap`): the inbox.
        let parent = match base {
            Some(b) if b.is_object() => {
                let mut b = b;
                if let Some(o) = b.as_object_mut() {
                    o.remove("__type");
                    o.insert("__type".into(), json!(if o.contains_key("ChangeKey") || o.get("Id").is_some_and(|i| i.as_str().is_some_and(|s| s.len() > 12)) { "FolderId:#Exchange" } else { "DistinguishedFolderId:#Exchange" }));
                }
                b
            }
            _ => json!({"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}),
        };
        let find = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
            "ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [
                {"__type": "PropertyUri:#Exchange", "FieldURI": "DateTimeReceived"}, {"__type": "PropertyUri:#Exchange", "FieldURI": "IsRead"},
                {"__type": "PropertyUri:#Exchange", "FieldURI": "From"}]},
            "ParentFolderIds": [parent], "Traversal": "Shallow",
            "Paging": {"__type": "IndexedPageView:#Exchange", "BasePoint": "Beginning", "Offset": 0, "MaxEntriesReturned": 100},
            "SortOrder": [{"__type": "SortResults:#Exchange", "Order": "Descending", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "DateTimeReceived"}}]}});
        let resp = match service::run_ews(state, acct, "FindItem", &find).await {
            Ok(v) => v,
            Err((_, msg)) => {
                out.push(json!({"Completed": false, "ErrorResults": msg, "Watermark": f["Watermark"], "RecentUniqueSenders": [], "UnseenCount": 0}));
                continue;
            }
        };
        let msg = &resp["Body"]["ResponseMessages"]["Items"][0];
        if msg["ResponseClass"] != "Success" {
            out.push(json!({"Completed": false, "ErrorResults": msg["MessageText"], "Watermark": f["Watermark"], "RecentUniqueSenders": [], "UnseenCount": 0}));
            continue;
        }
        let items = msg["RootFolder"]["Items"].as_array().cloned().unwrap_or_default();
        let (mut unseen, mut senders, mut newest) = (0, Vec::<String>::new(), None);
        for it in &items {
            let received = it["DateTimeReceived"].as_str().and_then(utc_ticks).unwrap_or(0);
            if newest.is_none() && received > 0 {
                newest = Some(received);
            }
            if last >= received {
                break;
            }
            if it["IsRead"] == false {
                unseen += 1;
                let sender = it.pointer("/From/Mailbox/Name").and_then(Value::as_str).map(str::to_owned);
                if let Some(s) = sender
                    && (senders.len() as i64) < max_senders
                    && !senders.contains(&s)
                {
                    senders.push(s);
                }
            }
        }
        out.push(json!({"Completed": true, "ErrorResults": null, "RecentUniqueSenders": senders, "UnseenCount": unseen,
            "Watermark": newest.unwrap_or_else(now_ticks).to_string()}));
    }
    Ok(json!({"Folders": out}))
}

/// Dispatches a native action. `None` when the action is not one of these.
pub async fn run(r: &Req, acct: &Account, action: &str, req: &Value) -> Option<Answer> {
    let ok = |v: Value| Some(Answer::Json(v));
    match action {
        // `GetOwaNonBootUserConfiguration`: the settings that are not needed for the first paint.
        "GetOwaNonBootUserConfiguration" => ok(json!({
            "ConnectorsActionableMessagesEnabled": true, "ConnectorsEnabled": true, "ConsumerSubscriptionExpireDates": null,
            "ConsumerSubscriptions": null, "EncryptedFirstName": null, "EncryptedLastName": null, "EncryptedPuid": null,
            "GroupFilesViewType": 0, "GroupsOneDriveDataProviderAvailable": false, "IsFormerFindTimeUser": false,
            "IsTenantInGracePeriod": false, "SmtpActionableMessagesEnabled": true
        })),
        "GetTimeZone" => {
            let opts = user_options(r, acct).await;
            ok(get_time_zone(req["needTimeZoneList"].as_bool().unwrap_or(false), opts["TimeZone"].as_str().unwrap_or("UTC")))
        }
        "GetPeopleFilters" => ok(get_people_filters(&r.state, acct).await),
        "GetFavorites" => ok(crate::favorites::get_favorites(&r.state, acct).await),
        "UpdateFavoriteFolder" => Some(crate::favorites::update_favorite_folder(r, acct, req).await),
        "GetTaskFolders" => ok(crate::taskgroups::get_task_folders(&r.state, acct).await),
        "StartSearchSession" => ok(crate::search::start_session(req)),
        "EndSearchSession" => ok(crate::search::end_session(req)),
        "GetSearchSuggestions" => ok(crate::search::suggestions(req)),
        "GetUserAvailabilityInternal" => match crate::availability::run(&r.state, acct, req).await {
            Ok(v) => ok(v),
            Err(_) => Some(Answer::Fault("ServiceArgumentException", "The request is invalid.")),
        },
        "ExecuteSearch" => ok(crate::search::execute(&r.state, acct, req).await),
        "GetMasterCategoryList" => {
            let cfg = boot::owa_user_configuration(&r.state, acct, false).await;
            ok(get_master_category_list(&cfg))
        }
        "UpdateMasterCategoryList" => Some(crate::categories::update(&r.state, acct, req).await),
        "CreateCalendarGroup" | "RenameCalendarGroup" | "DeleteCalendarGroup" | "CreateCalendar" | "RenameCalendar" | "DeleteCalendar"
        | "SetCalendarColor" | "SetCalendarHexColor" | "MoveCalendar" | "SetCalendarGroupOrder" => Some(crate::calgroups::run(r, acct, action, req).await),
        "CreateTaskFolder" | "RenameTaskFolder" | "DeleteTaskFolder" => Some(crate::taskgroups::run(r, acct, action, req).await),
        "GetFolderMruConfiguration" => ok(crate::userprefs::get_folder_mru(&r.state, acct).await),
        "GetOptionSummary" => ok(get_option_summary(&user_options(r, acct).await, crate::owa_user_options::email_signature(&r.state, acct).await)),
        "GetModernGroups" => ok(json!({
            "Header": {"ServerVersionInfo": {"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": "V2017_08_18"}},
            "Body": {"IsModernGroupsAddressListPresent": false, "JoinedGroups": [], "PinnedGroups": []}
        })),
        // On-premises
        "GetFlightsSettings" => Some(Answer::Fault("OwaNotSupportedException", "This method is not supported.")),
        "GetBposNavBarData" => Some(Answer::Fault("NotImplementedException", "The method or operation is not implemented.")),
        "GetFolderChangeDigest" => match get_folder_change_digest(&r.state, acct, req).await {
            Ok(v) => ok(v),
            Err(_) => Some(Answer::Fault("ServiceArgumentException", "The request is invalid.")),
        },
        _ => crate::clientcalls::run(r, acct, action, req).await,
    }
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn ticks_match_dotnet() {
        // 2026-12-05T16:55:28Z: ticks computed independently (days since 0001-01-01 * 864e9 + time of day).
        assert_eq!(utc_ticks("0001-01-01T00:00:00Z"), Some(0));
        assert_eq!(utc_ticks("1970-01-01T00:00:00Z"), Some(621_355_968_000_000_000));
        assert_eq!(utc_ticks("2026-12-05T16:55:28Z"), Some(639_320_865_280_000_000));
    }

    #[test]
    fn address_list_guids_are_stable_guids() {
        let g = address_list_guid("All Users");
        assert_eq!(g.len(), 36);
        assert_eq!(g, address_list_guid("All Users"));
        assert_ne!(g, address_list_guid("All Rooms"));
    }
}
