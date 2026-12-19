//! The calendar sharing commands of OWA's `service.svc` that work inside one organization and were still missing:
//! `GetSharingInformation` / `GetSharingInfo`, `SubscribeInternalCalendar`, `AcceptSharedCalendarInvite`,
//! `UpdateSharingPermissions`, `DeleteSharingPermission`, `UpdateSharingInvitation` and `DeleteSharingInvitation`.
//!
//! The client posts all of them (`Microsoft.Owa.Core.WebServices.js`, `Calendar.Sharing.Management*.js`, `Calendar.Sharing.Message.js`).

use crate::calshare_write::{self, Accept, Level};
use crate::icsmsg::message;
use crate::sharing_entity::{self as se, body_of, entity_error, error, respond};
use crate::{Req, actions::Answer};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{Account, Trustee, folder_rights as rights};
use serde_json::{Value, json};
use uuid::Uuid;

// `CalendarActionError`.
const E_INVALID_GROUP_ID: i32 = 3;
const E_UNABLE_TO_SUBSCRIBE: i32 = 25;
const E_CANNOT_SUBSCRIBE_OWN: i32 = 26;
const E_CANNOT_SUBSCRIBE_DL: i32 = 27;

const INTERNAL_ERROR: &str = "An internal server error occurred. The operation failed.";

fn internal(typ: &str) -> Answer {
    error(typ, "ErrorInternalServerError", INTERNAL_ERROR)
}

/// `GetSharingInfo(requestObject)`: `OWAService.GetSharingInfo` is `return null`.
pub fn get_sharing_info() -> Answer {
    Answer::Json(Value::Null)
}

/// `GetSharingInformation`: the sharing settings of a OneDrive Pro attachment URL. The constructor validates the URL, then the
/// command needs the user's OneDrive Pro attachment data provider, which a mailbox of an on-premises organization does not have.
pub fn get_sharing_information(req: &Value) -> Answer {
    let r = req.get("requestObject").filter(|v| v.is_object()).unwrap_or(req);
    if !r.is_object() || r.as_object().is_some_and(|o| o.is_empty()) {
        return Answer::FaultOwned("ArgumentNullException", "Value cannot be null.\r\nParameter name: The request object is null.".into());
    }
    if r["attachmentUrl"].as_str().is_none_or(str::is_empty) {
        return Answer::Fault("ArgumentException", "AttachmentUrl cannot be null or empty.");
    }
    Answer::Fault("InvalidOperationException", "The user has no data provider.")
}

fn action_answer(ok: bool, code: i32, extra: Vec<(&str, Value)>) -> Answer {
    let mut m = serde_json::Map::new();
    m.insert("WasSuccessful".into(), json!(ok));
    m.insert("ErrorCode".into(), json!(code));
    m.insert("NewCalendarEntryId".into(), Value::Null);
    m.insert("NewFolderId".into(), Value::Null);
    for (k, v) in extra {
        m.insert(k.into(), v);
    }
    Answer::Json(Value::Object(m))
}

/// `SubscribeInternalCalendar`: adds the calendar of an organization user to a calendar group of the caller (`request` is the
/// wrapped `SubscribeInternalCalendarRequest`).
pub async fn subscribe_internal_calendar(r: &Req, acct: &Account, req: &Value) -> Answer {
    let q = req.get("request").unwrap_or(&Value::Null);
    // `ValidateRequest`: the group guid, then the address (`SmtpAddress.Parse`).
    let Some(group) = q["ParentGroupGuid"].as_str().and_then(|g| Uuid::parse_str(g).ok()) else {
        return Answer::Fault("ErrorInvalidRequestException", "The Id is invalid.");
    };
    let Some(address) = q["EmailAddress"].as_str().filter(|a| valid_smtp(a)) else {
        return Answer::Fault("ErrorInvalidRequestException", "The SMTP address format is invalid.");
    };
    let address = address.trim().to_ascii_lowercase();
    // `RetrieveADRecipient`, then `publisherRecipient == null`: only a mailbox can be subscribed to.
    let store = &r.state.store;
    let publisher = store.account_by_address(&address).await.ok().flatten();
    let Some(publisher) = publisher else {
        // A distribution list is a recipient too: `ConvertToMailboxType == PublicDL`.
        let is_dl = match ex_http::directory(&r.state).snapshot().await {
            Ok(snap) => matches!(snap.resolve(&address), Some(ex_directory::Recipient::Group(_))),
            Err(_) => false,
        };
        return action_answer(false, if is_dl { E_CANNOT_SUBSCRIBE_DL } else { E_UNABLE_TO_SUBSCRIBE }, vec![]);
    };
    // Same `LegacyExchangeDN` as the session's mailbox owner.
    if publisher.id == acct.id {
        return action_answer(false, E_CANNOT_SUBSCRIBE_OWN, vec![]);
    }
    // The default groups of the mailbox exist once the calendar tree has been provisioned; then one request at a time changes it.
    let _ = crate::calgroups::provision(&r.state, acct).await;
    let _g = crate::calgroups::lock().lock().await;
    let Some(nodes) = crate::navnodes::Nodes::open(&r.state, acct).await else { return action_answer(false, E_UNABLE_TO_SUBSCRIBE, vec![]) };
    // `CalendarGroup.Bind(session, groupId)`: `ObjectNotFoundException` is `CalendarActionInvalidGroupId`.
    let Some(group_node) = nodes.calendar_nodes().await.into_iter().find(|n| n.is_group() && n.group_class_id() == Some(group)) else {
        return action_answer(false, E_INVALID_GROUP_ID, vec![]);
    };
    let remote = crate::navnodes::SharedRef::Primary { sharer_abeid: ex_rules::ids::address_book_entry_id(&ex_core::ids::legacy_dn(&publisher.primary_address)) };
    // `FindSharedGSCalendarEntry`: the entry of that publisher in this group, else a new one named after the publisher.
    let existing = nodes.find_shared_entry(&remote).await.filter(|n| n.parent_group() == Some(group));
    let node = match existing {
        Some(n) => Some(n),
        None => nodes.create_shared_entry_in(&publisher.display_name, &remote, group, &group_node.subject).await,
    };
    let ids = ex_ews::EwsIds::new(acct);
    match node {
        Some(n) => action_answer(true, 0, vec![("NewCalendarEntryId", json!({"Id": ids.item(n.item), "ChangeKey": ids.item_change_key(n.modseq)}))]),
        None => action_answer(false, E_UNABLE_TO_SUBSCRIBE, vec![]),
    }
}

/// `SmtpAddress.Parse`: `local@domain` without spaces.
fn valid_smtp(a: &str) -> bool {
    let a = a.trim();
    match a.split_once('@') {
        Some((l, d)) => !l.is_empty() && !d.is_empty() && !d.contains('@') && !a.chars().any(|c| c.is_whitespace() || c.is_control()),
        None => false,
    }
}

/// `AcceptSharedCalendarInvite`: accepts the invitation of a sharing message (`SharingMessages.Accept`) and answers the new
/// calendar entry. `request` is `{Body: {MessageId}}`.
pub async fn accept_shared_calendar_invite(r: &Req, acct: &Account, req: &Value) -> Answer {
    const TYPE: &str = "AcceptSharedCalendarInviteResponseMessage";
    let b = body_of(req);
    // `ValidateRequest`: `ErrorInvalidRequestException`, which becomes the response message's error.
    let Some(mid) = b["MessageId"]["Id"].as_str().filter(|s| !s.is_empty()) else { return error(TYPE, "ErrorInvalidRequest", "The request is invalid.") };
    match calshare_write::accept_sharing_message(r, acct, req, mid).await {
        Ok(n) => {
            let ids = ex_ews::EwsIds::new(acct);
            respond(message(TYPE, "NoError", "Success", None, vec![("NewCalendarEntryId", json!({"__type": "ItemId:#Exchange", "Id": ids.item(n.item), "ChangeKey": ids.item_change_key(n.modseq)}))]))
        }
        // `ObjectNotFoundException` is `ErrorInvalidOperationException(ErrorInvalidId)`.
        Err(Accept::Invalid) => error(TYPE, "ErrorInvalidOperation", "The Id is invalid."),
        // `FailedToAddSharedCalendarException` is a `StoragePermanentException`.
        Err(Accept::Failed) => internal(TYPE),
    }
}

/// `CalendarPermissionLevel` of a `CalendarSharingDetailLevel` (`SharingPermissionTypeConverter.Convert`).
fn permission_of(level: Level, private: bool) -> u8 {
    match level {
        Level::Disabled => se::NONE,
        Level::AvailabilityOnly => se::FREE_BUSY,
        Level::LimitedDetails => se::LIMITED,
        Level::FullDetails => se::FULL,
        Level::Editor => se::EDITOR,
        Level::Delegate if private => se::DELEGATE_PRIVATE,
        Level::Delegate => se::DELEGATE,
        Level::Custom => se::CUSTOM,
    }
}

/// The `CalendarSharingDetailLevel` a permission level is granted as.
fn level_of_permission(p: u8) -> Level {
    match p {
        se::FREE_BUSY => Level::AvailabilityOnly,
        se::LIMITED => Level::LimitedDetails,
        se::FULL => Level::FullDetails,
        se::EDITOR => Level::Editor,
        se::DELEGATE | se::DELEGATE_PRIVATE => Level::Delegate,
        se::NONE => Level::Disabled,
        _ => Level::Custom,
    }
}

/// `ToXsoSharingId`: `Encoding.UTF8.GetString(Convert.FromBase64String(id))`.
fn xso_id(id: &str) -> Option<String> {
    String::from_utf8(B64.decode(id).ok()?).ok()
}

/// The permission entry whose principal's index string (`FindMatchingPermission`, ordinal ignore case) is `id`.
async fn find_user(r: &Req, folder: i64, id: &str) -> Option<(u32, Account)> {
    for ace in r.state.store.folder_acl(folder).await.unwrap_or_default() {
        let Trustee::Account(uid) = ace.trustee else { continue };
        if let Ok(u) = r.state.store.account(uid).await
            && ex_core::ids::legacy_dn(&u.primary_address).eq_ignore_ascii_case(id)
        {
            return Some((ace.rights, u));
        }
    }
    None
}

/// The rights `BusinessSharingPermissionDataProvider.Update` gives the Default entry for a level; `None` for a level it throws on.
fn default_rights(p: u8) -> Option<u32> {
    let fb = rights::FREE_BUSY_DETAILED;
    Some(match p {
        se::NONE => 0,
        se::FREE_BUSY => rights::VISIBLE | rights::FREE_BUSY_SIMPLE,
        se::LIMITED => rights::VISIBLE | fb,
        se::FULL => fb | rights::ROLE_REVIEWER,
        se::EDITOR => fb | rights::ROLE_EDITOR,
        _ => return None,
    })
}

/// `UpdateSharingPermissions`: changes the level of one permission (`SharingPermissions.Update`); a user gets the invitation
/// message again (`SharingUpdateSubject`), the Default entry ("My Organization") is changed in place.
pub async fn update_sharing_permissions(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(update_sharing_permissions_inner(r, acct, req)).await
}

async fn update_sharing_permissions_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    const TYPE: &str = "UpdateSharingPermissionsResponseMessage";
    let b = body_of(req);
    let rec = &b["SharingRecipient"];
    let (Some(_), Some(level_name), true) = (rec["EmailAddress"].as_str(), rec["DetailLevel"].as_str(), b["CalendarId"].is_object()) else {
        return error(TYPE, "ErrorInvalidRequest", "The request is invalid.");
    };
    let (folder, is_default) = match se::resolve(r, acct, TYPE, &b["CalendarId"]).await {
        Ok(f) => f,
        Err(a) => return a,
    };
    // `Enum.Parse(typeof(CalendarSharingDetailLevel), ...)` is an `ArgumentException`.
    let Some(level) = Level::parse(level_name) else { return internal(TYPE) };
    let wanted = permission_of(level, rec["ViewPrivateAppointments"].as_bool().unwrap_or(false));
    // The entity key: `Id` through `ToXsoSharingId` (a missing or malformed id is an exception of the entity set).
    let Some(id) = rec["Id"].as_str().and_then(xso_id) else { return internal(TYPE) };
    // `Validate`: a custom level cannot be set.
    if wanted == se::CUSTOM {
        return entity_error(TYPE, "");
    }
    let store = &r.state.store;
    if id == "Default" {
        // `Read`: the Default entry; then `BusinessSharingPermissionDataProvider.Update`.
        let acl = store.folder_acl(folder.id).await.unwrap_or_default();
        let current = acl.iter().find(|a| a.trustee == Trustee::Default).map_or(0, |a| a.rights);
        if se::permission_level(current, None, false) != wanted {
            let Some(new) = default_rights(wanted) else { return internal(TYPE) };
            if store.set_folder_ace(folder.id, Trustee::Default, new).await.is_err() {
                return internal(TYPE);
            }
        }
        return respond(message(TYPE, "NoError", "Success", None, vec![]));
    }
    let Some((rt, user)) = find_user(r, folder.id, &id).await else {
        return error(TYPE, "ErrorItemNotFound", &format!("Requested permission '{id}' cannot be found."));
    };
    let delegate = if is_default { calshare_write::delegates(r, acct).await.users.get(&user.primary_address.to_ascii_lowercase()).copied() } else { None };
    if se::permission_level(rt, delegate, is_default) != wanted {
        let private = wanted == se::DELEGATE_PRIVATE;
        if se::grant(r, acct, req, &folder, is_default, &user.primary_address, Some(&user.display_name), level_of_permission(wanted), private, true).await.is_err() {
            return entity_error(TYPE, "");
        }
    }
    respond(message(TYPE, "NoError", "Success", None, vec![]))
}

/// `DeleteSharingPermission`: removes one permission (a delegate as a delegate) and tells the user by mail. The Default entry
/// cannot be removed; a permission that does not exist is removed already.
pub async fn delete_sharing_permission(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(delete_sharing_permission_inner(r, acct, req)).await
}

async fn delete_sharing_permission_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    const TYPE: &str = "DeleteSharingPermissionResponseMessage";
    let b = body_of(req);
    let (Some(raw), true) = (b["SharingPermissionId"].as_str(), b["CalendarId"].is_object()) else {
        return error(TYPE, "ErrorInvalidRequest", "The request is invalid.");
    };
    let (folder, is_default) = match se::resolve(r, acct, TYPE, &b["CalendarId"]).await {
        Ok(f) => f,
        Err(a) => return a,
    };
    let Some(id) = xso_id(raw) else { return internal(TYPE) };
    // `CannotRemoveDefaultSharingPermission` is an `InvalidRequestException`.
    if id == "Default" {
        return entity_error(TYPE, "");
    }
    if let Some((_, user)) = find_user(r, folder.id, &id).await {
        let is_delegate = is_default && calshare_write::delegates(r, acct).await.users.contains_key(&user.primary_address.to_ascii_lowercase());
        // `RemoveDelegate` removes the calendar permission with the delegate; anything else loses its entry.
        let removed = is_delegate && calshare_write::remove_delegate(r, acct, &user.primary_address).await;
        if !removed && r.state.store.remove_folder_ace(folder.id, Trustee::Account(user.id)).await.is_err() {
            return internal(TYPE);
        }
        notify_removal(r, acct, req, &user, &folder.display_name, is_default).await;
    }
    respond(message(TYPE, "NoError", "Success", None, vec![("SharingPermissionId", json!(raw))]))
}

/// `SharingExtensions.SendSharingDeleteNotification`: a message from the owner to the user whose permission was removed.
async fn notify_removal(r: &Req, acct: &Account, req: &Value, user: &Account, calendar_name: &str, primary: bool) {
    let who = format!("{} ({})", acct.display_name, acct.primary_address);
    let text = if primary {
        format!("{who} has removed the sharing permissions for an Outlook calendar previously shared with you.")
    } else {
        format!("{who} has removed the sharing permissions for an Outlook calendar called \"{calendar_name}\" previously shared with you.")
    };
    let esc = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let item = json!({"__type": "Message:#Exchange", "ItemClass": "IPM.Note", "Subject": "I've removed permissions on your shared calendar",
        "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": format!("<html><body><p>{esc}</p></body></html>")},
        "ToRecipients": [{"__type": "EmailAddressWrapper:#Exchange", "Name": user.display_name, "EmailAddress": user.primary_address, "RoutingType": "SMTP", "MailboxType": "Mailbox"}]});
    let header = req.get("Header").cloned().unwrap_or_else(|| json!({"RequestServerVersion": "Exchange2013"}));
    let call = json!({"Header": header, "Body": {"MessageDisposition": "SendAndSaveCopy", "Items": [item]}});
    // The permission is gone either way; a message that cannot be sent is not reported to the client here.
    let _ = Box::pin(crate::service::run_ews(&r.state, acct, "CreateItem", &call)).await;
}

/// `UpdateSharingInvitation`: the invitations of the consumer calendar sharing need the mailbox's NetId, which an on-premises
/// mailbox does not have (`CalendarReference.RequireNetId`).
pub async fn update_sharing_invitation(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(se::invitations_unavailable(r, acct, req, "UpdateSharingInvitationResponseMessage")).await
}

/// `DeleteSharingInvitation`: as `UpdateSharingInvitation`.
pub async fn delete_sharing_invitation(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(se::invitations_unavailable(r, acct, req, "DeleteSharingInvitationResponseMessage")).await
}

/// `UpdateDelegateSharingPermission`: the meeting message delivery option of the mailbox's delegates (`CalendaringContainer
/// .SetGlobalSettings` -> `DelegateDataProvider.SetDelegateMeetingMessageDestination`). `CalendarId` has to be there, but the option is
/// a mailbox setting. The converter is strict: `None` and `NoForward` have no `DelegateMeetingMessageDestination`.
pub async fn update_delegate_sharing_permission(r: &Req, acct: &Account, req: &Value) -> Answer {
    const TYPE: &str = "UpdateDelegateSharingPermissionResponseMessage";
    let b = body_of(req);
    if !b["CalendarId"].is_object() {
        return error(TYPE, "ErrorInvalidRequest", "The request is invalid.");
    }
    // `DeliverMeetingRequestsType` as its name or its number (a member that is missing is `None`).
    let option = match &b["SelectedDeliveryOption"] {
        Value::String(s) => calshare_write::delivery_number(s),
        Value::Number(n) => n.as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(0),
        _ => 0,
    };
    if !matches!(option, 1..=3) || !calshare_write::set_delivery(r, acct, option).await {
        return internal(TYPE);
    }
    respond(message(TYPE, "NoError", "Success", None, vec![]))
}
