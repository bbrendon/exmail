//! Small actions of OWA's `service.svc` that the client posts and that were still answered 404: `UpdateGlobalDelegateOptions`,
//! `GetMessageCategory`, `ReportMessageToSafetyLibrary`, `GetSupportOfficeFaqs` and `GetAttachmentDownloadToken`.

use crate::calshare_write;
use crate::icsmsg::message;
use crate::options::success;
use crate::sharing_entity::{body_of, error, respond};
use crate::{Req, actions::Answer, categories};
use ex_store::{Account, FolderRole};
use serde_json::{Value, json};

const INTERNAL_ERROR: &str = "An internal server error occurred. The operation failed.";

/// `UpdateGlobalDelegateOptions`: the delivery option of the meeting messages of the delegates, set from the default calendar's
/// permission dialog. A folder that is not the default calendar changes nothing (the command compares the id with
/// `GetDefaultFolderId(Calendar)`); a request without `CalendarId` is `ErrorInvalidRequest`. `DeliverMeetingRequestsType`
/// converts as `DelegateUtilities.ConvertToDeliverRuleType` (a missing member, `None`, is DelegatesAndMe), the option is
/// written only when it differs from the current one.
pub async fn update_global_delegate_options(r: &Req, acct: &Account, req: &Value) -> Answer {
    const TYPE: &str = "UpdateGlobalDelegateOptionsResponseMessage";
    let b = body_of(req);
    let Some(id) = b["CalendarId"].as_object().map(|o| o.get("Id").and_then(Value::as_str).unwrap_or_default()) else {
        return error(TYPE, "ErrorInvalidRequest", "The request is invalid.");
    };
    // `ServiceIdConverter.ConvertFromConcatenatedId`: an id that is not an id of this mailbox's folders.
    let Some(folder) = ex_ews::EwsIds::new(acct).folder_store_id(id) else {
        return error(TYPE, "ErrorInvalidIdMalformed", "Id must be non-empty.");
    };
    let done = || respond(message(TYPE, "NoError", "Success", None, vec![]));
    let is_default_calendar = r.state.store.folder_by_role(acct.id, FolderRole::Calendar).await.is_ok_and(|c| c.id == folder);
    if !is_default_calendar {
        return done();
    }
    let option = match &b["SelectedDeliveryOption"] {
        Value::String(s) => calshare_write::delivery_number(s),
        Value::Number(n) => n.as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(-1),
        _ => 0,
    };
    if !(0..=4).contains(&option) {
        return error(TYPE, "ErrorInvalidRequest", "The request is invalid.");
    }
    if calshare_write::delegates(r, acct).await.delivery != option {
        // `ConvertToDeliverRuleType`: `None` (and any unnamed value) stands for DelegatesAndMe.
        let rule = if option == 0 { 2 } else { option };
        if !calshare_write::set_delivery(r, acct, rule).await {
            return error(TYPE, "ErrorInternalServerError", INTERNAL_ERROR);
        }
    }
    done()
}

/// `GetMessageCategory`: the master category list as `Get-MessageCategory` lists it (`MessageCategoryDataProvider`: every
/// category with its name and colour).
pub async fn get_message_category(r: &Req, acct: &Account) -> Answer {
    let Some(list) = categories::master_list(&r.state, acct).await else {
        return Answer::Json(crate::options::failure("V2017_07_11", 2, "The mailbox could not be opened.", false));
    };
    let cats: Vec<Value> = list.iter().map(|c| json!({"Color": c["Color"].as_i64().unwrap_or(-1), "Name": c["Name"]})).collect();
    Answer::Json(success("V2017_07_11", json!({"MessageCategoryCollection": {"MessageCategories": cats}})))
}

/// `SafetyApiAction` of the request: its number or its name.
fn safety_action(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => ["None", "Junk", "NotJunk", "Phish", "Compromised", "Unsubscribe", "Category"].iter().position(|n| n.eq_ignore_ascii_case(s)).map(|i| i as i64),
        _ => None,
    }
}

/// `ReportMessageToSafetyLibrary`: the "Junk" / "Not junk" / "Phishing" report of a message. The bulk path needs
/// `MessageSafetyReporting`, a datacenter setting, so each message goes through `ReportingDynamicLoader.TryReportMessage`:
/// Junk and Phish take the sender off the safe lists, put it on the blocked list (an unknown external sender) and move the
/// message to Junk Email; NotJunk does the opposite and moves it to the Inbox. That is `MarkAsJunk` of EWS (the same
/// `JunkEmailRule` logic), whose answer for the item decides the entry of `ReportSucccess`. Other actions are refused
/// before the first message is touched.
pub async fn report_message_to_safety_library(r: &Req, acct: &Account, req: &Value) -> Answer {
    let o = req.get("request").filter(|v| v.is_object()).unwrap_or(req);
    let ids: Vec<&str> = o["ItemIds"].as_array().map(|a| a.iter().map(|i| i["Id"].as_str().unwrap_or_default()).collect()).unwrap_or_default();
    let action = safety_action(&o["ReportAction"]).unwrap_or(0);
    // `Validate`: no items, no action, or Category without action data.
    if ids.is_empty() || action == 0 || (action == 6 && o["ActionData"].is_null()) {
        return Answer::FaultOwned("ServiceResponseException", "ErrorInvalidRequest: The request is invalid.".to_owned());
    }
    if !matches!(action, 1..=3) {
        return Answer::Fault("ArgumentNotSupportedException", "Dynamic loader only supports safety actions of \"Junk\", \"NotJunk\" and \"Phish\"\r\nParameter name: action");
    }
    let is_junk = action != 2;
    let hdr = o.get("Header").cloned().unwrap_or_else(|| json!({"RequestServerVersion": "Exchange2013"}));
    let mut results = Vec::with_capacity(ids.len());
    for id in ids.iter().take(1000) {
        let call = json!({"Header": hdr, "Body": {"IsJunk": is_junk, "MoveItem": true, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": id}]}});
        // A message that cannot be bound or moved makes the loader answer false (it logs and swallows the exception).
        let moved = match Box::pin(crate::service::run_ews(&r.state, acct, "MarkAsJunk", &call)).await {
            Ok(v) => {
                let m = &v["Body"]["ResponseMessages"]["Items"][0];
                m["ResponseClass"] == "Success" && !m["MovedItemId"].is_null()
            }
            Err(_) => false,
        };
        results.push(moved);
    }
    Answer::Json(json!({"Header": {"ServerVersionInfo": crate::service::server_version_info()}, "ReportSucccess": results}))
}

/// `GetSupportOfficeFaqs`: the answers come from a web service of Microsoft (`SupportBcqrOfficeFaqs`, enabled for consumer and
/// datacenter only); with the setting off the command answers an empty `GetSupportFaqsResponse`.
pub fn get_support_office_faqs() -> Answer {
    Answer::Json(json!({"_type": null, "instrumentation": null, "webPages": null, "relatedSearches": null}))
}

/// `GetAttachmentDownloadToken`: the token for downloads from a separate download host. No download domain is configured
/// (`EnableDownloadDomains` is off by default), so the token is the marker `NoDownloadDomainConfigured`. With a `redirect`
/// parameter the command builds the URL of the download host from the empty domain (`https://` + path), which is no URL:
/// `Uri.TryCreate` fails and the command ends the request with 400 (`InvalidNextLocationUrl`; a `redirect` without a query
/// string is `InvalidRedirectParameter`, also 400).
pub fn get_attachment_download_token() -> Answer {
    Answer::Json(json!("NoDownloadDomainConfigured"))
}
