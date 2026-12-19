//! Calendar sharing: the read side of the calendar folder's permission table.
//!
//! Exchange's `GetCalendarSharingPermissions` lists the folder's `CalendarFolderPermission` entries of internal users (and
//! external users, which exmail has none of) with the detail level each stands for
//! (`CalendarSharingPermissionsUtils.GetSharingDetailLevelFromPermissionLevel`). exmail reads the same table from the store's
//! folder ACL (`Store::folder_acl`, which the `Add-MailboxFolderPermission` cmdlets write).
//!
//! The writers are in `calshare_write.rs`. Delegates (the `Delegate` level, `ViewPrivateAppointments`, the delivery
//! option) come from the EWS delegate list (`calshare_write::delegates`).

use crate::{Req, actions::Answer};
use ex_store::{Account, FolderRole, Trustee};
use serde_json::{Value, json};

/// `CalendarSharingPermissionsUtils.CalculateAllowedDetailLevels` for an internal user (maximum: Editor, Delegate on the
/// default calendar).
fn allowed_levels(is_default: bool) -> Value {
    if is_default {
        json!(["AvailabilityOnly", "LimitedDetails", "FullDetails", "Editor", "Delegate"])
    } else {
        json!(["FullDetails", "Editor"])
    }
}

/// `GetCalendarSharingPermissions.ExecuteForNonConsumerMailbox` for the folder `calendar_id` (an EWS folder id).
pub(crate) async fn get_permissions(r: &Req, acct: &Account, calendar_id: &str) -> Answer {
    let store = &r.state.store;
    let Some(fid) = ex_ews::EwsIds::new(acct).folder_store_id(calendar_id) else { return Answer::Fault("ErrorInvalidRequestException", "The request is invalid.") };
    let Ok(folder) = store.folder(acct.id, fid).await else { return Answer::Fault("ErrorInvalidRequestException", "The request is invalid.") };
    if !folder.folder_class.to_ascii_lowercase().starts_with("ipf.appointment") {
        return Answer::Fault("ErrorInvalidRequestException", "The request is invalid.");
    }
    let is_default = store.folder_by_role(acct.id, FolderRole::Calendar).await.is_ok_and(|c| c.id == fid);
    let dels = crate::calshare_write::delegates(r, acct).await;
    let mut recipients = Vec::new();
    for ace in store.folder_acl(fid).await.unwrap_or_default() {
        // `IsPrincipalInteresting`: internal users (default and anonymous entries are no principals of that kind).
        let Trustee::Account(id) = ace.trustee else { continue };
        let Ok(user) = store.account(id).await else { continue };
        let delegate = dels.users.get(&user.primary_address.to_ascii_lowercase()).copied();
        let Some((level, private)) = crate::calshare_write::level_of(ace.rights, is_default, delegate) else { continue };
        let level = level.name();
        recipients.push(json!({
            "EmailAddress": {"Name": user.display_name, "EmailAddress": user.primary_address, "RoutingType": "SMTP", "MailboxType": "Mailbox"},
            "CurrentDetailLevel": level, "ID": ex_core::ids::legacy_dn(&user.primary_address), "AllowedDetailLevels": allowed_levels(is_default),
            "IsInsideOrganization": true, "FromPermissionsTable": true, "BrowseUrl": null, "ICalUrl": null, "HandlerType": "Internal",
            "ViewPrivateAppointments": private}));
    }
    Answer::Json(json!({"ErrorCode": 0, "WasSuccessful": true, "AnonymousSharingMaxDetailLevel": null, "CurrentDeliveryOption": dels.delivery,
        "IsAnonymousSharingEnabled": false, "Recipients": recipients}))
}
