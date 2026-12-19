//! The calendar sharing entity commands of OWA's `service.svc`: `GetSharingPermissions`, `GetSharingPermissionInfo`,
//! `CreateSharingPermission` and `GetSharingInvitations`.
//!
//!
//! On premises without federation or anonymous publishing the only sharing provider is the internal one, which exists for a
//! recipient that is a mailbox of the organization; every other recipient has no sharing handler.

use crate::calshare_write::{self, Level, Target};
use crate::icsmsg::message;
use crate::{Req, actions::Answer};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::{Account, Folder, FolderRole, Trustee, folder_rights as rights};
use serde_json::{Value, json};

/// `CalendarPermissionLevel`: None, FreeBusy, LimitedDetails, FullDetails, Editor, DelegateWithoutPrivateEventAccess,
/// DelegateWithPrivateEventAccess, Custom.
pub(crate) const NONE: u8 = 0;
pub(crate) const FREE_BUSY: u8 = 1;
pub(crate) const LIMITED: u8 = 2;
pub(crate) const FULL: u8 = 3;
pub(crate) const EDITOR: u8 = 4;
pub(crate) const DELEGATE: u8 = 5;
pub(crate) const DELEGATE_PRIVATE: u8 = 6;
pub(crate) const CUSTOM: u8 = 7;

/// `SharingPermissionTypeConverter.Convert(CalendarPermissionLevel)`: the `CalendarSharingDetailLevel` name.
fn detail_name(level: u8) -> &'static str {
    ["Disabled", "AvailabilityOnly", "LimitedDetails", "FullDetails", "Editor", "Delegate", "Delegate", "Custom"][usize::from(level.min(CUSTOM))]
}

/// `GetEWSAllowedStringDetailLevels`: the names of the levels, each once.
fn detail_names(levels: &[u8]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for l in levels {
        let n = detail_name(*l);
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// `BusinessSharingPermissionDataProvider.GetAllowedSharingPermissionLevels` for a recipient with the internal provider
/// (`detailLevel` Editor: nothing is cut off). `InternalSharingLocalFolderCreation` is off on premises, so a secondary calendar
/// offers FullDetails and Editor only.
fn allowed_internal(is_default: bool) -> Vec<u8> {
    if is_default { vec![FREE_BUSY, LIMITED, FULL, EDITOR, DELEGATE, DELEGATE_PRIVATE] } else { vec![FULL, EDITOR] }
}

/// `CalendarFolderPermissionConverter.GetPermissionLevel`.
pub(crate) fn permission_level(r: u32, delegate: Option<bool>, is_default: bool) -> u8 {
    let level = match calshare_write::role(r) {
        0 => NONE,
        3 => EDITOR,
        7 => FULL,
        9 if r & !(rights::VISIBLE | rights::FREE_BUSY_SIMPLE | rights::FREE_BUSY_DETAILED) == 0 => {
            if r & rights::FREE_BUSY_DETAILED != 0 {
                LIMITED
            } else if r & rights::FREE_BUSY_SIMPLE != 0 {
                FREE_BUSY
            } else {
                CUSTOM
            }
        }
        _ => CUSTOM,
    };
    match (is_default, level, delegate) {
        (true, EDITOR, Some(true)) => DELEGATE_PRIVATE,
        (true, EDITOR, Some(false)) => DELEGATE,
        _ => level,
    }
}

/// `ToEntitiesSharingPermissionId`.
pub(crate) fn entity_id(xso_id: &str) -> String {
    B64.encode(xso_id.as_bytes())
}

fn wrapper(name: Option<&str>, address: &str, mailbox_type: Option<&str>) -> Value {
    let mut m = serde_json::Map::new();
    if let Some(n) = name {
        m.insert("Name".into(), json!(n));
    }
    m.insert("EmailAddress".into(), json!(address));
    m.insert("RoutingType".into(), json!("SMTP"));
    if let Some(t) = mailbox_type {
        m.insert("MailboxType".into(), json!(t));
    }
    Value::Object(m)
}

pub(crate) fn body_of(req: &Value) -> &Value {
    if req.get("Body").is_some_and(Value::is_object) { &req["Body"] } else { req }
}

pub(crate) fn respond(msg: Value) -> Answer {
    Answer::Json(json!({"Header": {"ServerVersionInfo": crate::service::server_version_info()}, "Body": msg}))
}

pub(crate) fn error(typ: &str, code: &str, text: &str) -> Answer {
    respond(message(typ, code, "Error", Some(text), vec![]))
}

/// The error an `Entities.DataModel.InvalidRequestException` (a `StoragePermanentException`, unmapped) becomes.
pub(crate) fn entity_error(typ: &str, violation: &str) -> Answer {
    let _ = violation;
    error(typ, "ErrorInternalServerError", "An internal server error occurred. The operation failed.")
}

/// `EntitiesHelper.GetCalendar`: the calendar folder of a `TargetFolderId`, and whether it is the default calendar.
pub(crate) async fn resolve(r: &Req, acct: &Account, typ: &str, calendar_id: &Value) -> Result<(Folder, bool), Answer> {
    let base = calendar_id.get("BaseFolderId").filter(|b| b.is_object()).unwrap_or(calendar_id);
    let distinguished = base["__type"].as_str().is_some_and(|t| t.starts_with("DistinguishedFolderId"));
    let id = match (distinguished, base["Id"].as_str()) {
        (true, Some(name)) => match FolderRole::parse(name) {
            Some(role) => match r.state.store.folder_by_role(acct.id, role).await {
                Ok(f) => Some(ex_ews::EwsIds::new(acct).folder(f.id)),
                Err(_) => None,
            },
            None => None,
        },
        (false, Some(id)) if !id.is_empty() => Some(id.to_owned()),
        _ => None,
    };
    let Some(id) = id else { return Err(error(typ, "ErrorInvalidIdMalformed", "Id must be non-empty.")) };
    match calshare_write::calendar(r, acct, &id).await {
        Some(found) => Ok(found),
        None => Err(error(typ, "ErrorFolderNotFound", "The specified folder could not be found in the store.")),
    }
}

/// `GetSharingPermissions`: every permission entry of an organization user, and on the default calendar the Default entry.
/// Boxed here so the caller's frame holds a pointer, not this command's whole future (`calendar_calls_fit_in_a_small_stack`).
pub async fn get_sharing_permissions(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(get_sharing_permissions_inner(r, acct, req)).await
}

async fn get_sharing_permissions_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    const TYPE: &str = "GetSharingPermissionsResponseMessage";
    let b = body_of(req);
    // `ValidateRequest`: no calendar id is `ErrorInvalidRequest`.
    if !b["CalendarId"].is_object() {
        return error(TYPE, "ErrorInvalidRequest", "The request is invalid.");
    }
    let (folder, is_default) = match resolve(r, acct, TYPE, &b["CalendarId"]).await {
        Ok(f) => f,
        Err(a) => return a,
    };
    let store = &r.state.store;
    let dels = if is_default { calshare_write::delegates(r, acct).await } else { calshare_write::Delegates { users: Default::default(), delivery: 1 } };
    let allowed = detail_names(&allowed_internal(is_default));
    let mut recipients = Vec::new();
    let mut default_rights = None;
    for ace in store.folder_acl(folder.id).await.unwrap_or_default() {
        match ace.trustee {
            Trustee::Account(id) => {
                let Ok(user) = store.account(id).await else { continue };
                let delegate = dels.users.get(&user.primary_address.to_ascii_lowercase()).copied();
                let level = permission_level(ace.rights, delegate, is_default);
                recipients.push(json!({
                    "EmailAddress": wrapper(Some(&user.display_name), &user.primary_address, None),
                    "CurrentDetailLevel": detail_name(level), "Id": entity_id(&ex_core::ids::legacy_dn(&user.primary_address)),
                    "AllowedDetailLevels": allowed, "IsInsideOrganization": true, "ViewPrivateAppointments": level == DELEGATE_PRIVATE,
                    "IsRemovable": true}));
            }
            Trustee::Default => default_rights = Some(ace.rights),
            _ => {}
        }
    }
    if is_default {
        // `CalendarFolderPermissionConverter`: the Default entry, "My Organization", whose levels are None..Editor.
        let level = permission_level(default_rights.unwrap_or(0), None, false);
        recipients.push(json!({
            "EmailAddress": wrapper(Some("My Organization"), "", None),
            "CurrentDetailLevel": detail_name(level), "Id": entity_id("Default"),
            "AllowedDetailLevels": detail_names(&[NONE, FREE_BUSY, LIMITED, FULL, EDITOR]), "IsInsideOrganization": true,
            "ViewPrivateAppointments": false, "IsRemovable": false}));
    }
    respond(message(TYPE, "NoError", "Success", None, vec![("Recipients", Value::Array(recipients)), ("CurrentDeliveryOption", json!(dels.delivery))]))
}

/// The internal domains of the organization (`CachedOrganizationConfiguration.Domains.IsInternal`).
fn is_internal_domain(r: &Req, domain: &str) -> bool {
    r.state.config.domains.iter().any(|d| d.eq_ignore_ascii_case(domain))
}

/// `SmtpAddress.IsValidSmtpAddress`.
fn valid_smtp(a: &str) -> bool {
    match a.split_once('@') {
        Some((l, d)) => !l.is_empty() && !d.is_empty() && !d.contains('@') && !a.chars().any(|c| c.is_whitespace() || c.is_control()),
        None => false,
    }
}

/// `GetSharingPermissionInfo`: what the user may grant the recipient. A recipient without a sharing handler (not a mailbox of the
/// organization) cannot be shared with: `IsSharingAllowed` false and an empty `Recipient`.
/// Boxed here so the caller's frame holds a pointer, not this command's whole future (`calendar_calls_fit_in_a_small_stack`).
pub async fn get_sharing_permission_info(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(get_sharing_permission_info_inner(r, acct, req)).await
}

async fn get_sharing_permission_info_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    const TYPE: &str = "GetSharingPermissionInfoResponseMessage";
    let b = body_of(req);
    // `GetSharingPermissionInfoRequest.ValidateRequest`.
    let (Some(address), true) = (b["EmailAddress"].as_str(), b["CalendarId"].is_object()) else {
        return error(TYPE, "ErrorInvalidRequest", "The request is invalid.");
    };
    if !valid_smtp(address) {
        return error(TYPE, "ErrorInvalidRequest", "The request is invalid.");
    }
    let (_, is_default) = match resolve(r, acct, TYPE, &b["CalendarId"]).await {
        Ok(f) => f,
        Err(a) => return a,
    };
    let recipient = r.state.store.account_by_address(&address.to_ascii_lowercase()).await.ok().flatten();
    let empty = json!({"AllowedDetailLevels": null, "CurrentDetailLevel": null, "EmailAddress": null, "Id": null, "IsInsideOrganization": false,
        "IsRemovable": false, "ViewPrivateAppointments": false});
    // `SharingProviderLocator.TryGetProvider`: only a mailbox of the organization has the internal provider.
    let levels = if recipient.is_some() { allowed_internal(is_default) } else { Vec::new() };
    if levels.is_empty() {
        return respond(message(TYPE, "NoError", "Success", None, vec![("Recipient", empty), ("IsSharingAllowed", json!(false))]));
    }
    let who = match &recipient {
        Some(a) => wrapper(Some(&a.display_name), &a.primary_address, Some("Mailbox")),
        None => wrapper(Some(address), address, Some("Unknown")),
    };
    let names = detail_names(&levels);
    // `levels` always holds FullDetails here, which is the current level the command names.
    let domain = address.rsplit_once('@').map_or("", |(_, d)| d);
    let info = json!({"AllowedDetailLevels": names, "CurrentDetailLevel": "FullDetails", "EmailAddress": who, "Id": null,
        "IsInsideOrganization": is_internal_domain(r, domain), "IsRemovable": true, "ViewPrivateAppointments": false});
    respond(message(TYPE, "NoError", "Success", None, vec![("Recipient", info), ("IsSharingAllowed", json!(true))]))
}

/// `CreateSharingPermission`: grants the recipient a level and sends the sharing invitation; answers the new permission's id.
/// Boxed here so the caller's frame holds a pointer, not this command's whole future (`calendar_calls_fit_in_a_small_stack`).
pub async fn create_sharing_permission(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(create_sharing_permission_inner(r, acct, req)).await
}

async fn create_sharing_permission_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    const TYPE: &str = "CreateSharingPermissionResponseMessage";
    let b = body_of(req);
    let rec = &b["SharingRecipient"];
    // `CreateSharingPermissionRequest.ValidateRequest`.
    let (Some(address), Some(level_name), true) = (rec["EmailAddress"].as_str(), rec["DetailLevel"].as_str(), b["CalendarId"].is_object()) else {
        return error(TYPE, "ErrorInvalidRequest", "The request is invalid.");
    };
    let (folder, is_default) = match resolve(r, acct, TYPE, &b["CalendarId"]).await {
        Ok(f) => f,
        Err(a) => return a,
    };
    // `Enum.Parse(typeof(CalendarSharingDetailLevel), ...)`: an unknown name is an `ArgumentException`.
    let Some(level) = Level::parse(level_name) else { return error(TYPE, "ErrorInternalServerError", "An internal server error occurred. The operation failed.") };
    // `ValidateEmailAddress`, `ValidatePermissionsAndCalendar`: `InvalidRequestException` ("Your request can't be completed. ...").
    if address.trim().is_empty() || !valid_smtp(address) || level == Level::Custom {
        return entity_error(TYPE, "");
    }
    let private = rec["ViewPrivateAppointments"].as_bool().unwrap_or(false);
    match grant(r, acct, req, &folder, is_default, address, rec["DisplayName"].as_str(), level, private, false).await {
        Ok(id) => respond(message(TYPE, "NoError", "Success", None, vec![("SharingPermissionId", json!(entity_id(&id)))])),
        Err(()) => entity_error(TYPE, ""),
    }
}

/// `SharingPermissionDataProvider.SendSharingMessageItem` for an organization user: the delegate bookkeeping and the level the
/// calendar can grant (`CalculateDetailLevelAndDelegateAndPrivateItemAccess`), then the permission and the invitation message
/// (`SharingMessageSubject`, or `SharingUpdateSubject` for an update). `Err` is an `InvalidRequestException` or
/// `NoSharingHandlerFoundException`; `Ok` is the XSO id of the permission.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn grant(r: &Req, acct: &Account, req: &Value, folder: &Folder, is_default: bool, address: &str, display_name: Option<&str>, level: Level, private: bool, update: bool) -> Result<String, ()> {
    let user = r.state.store.account_by_address(&address.to_ascii_lowercase()).await.ok().flatten();
    // A recipient that is not a delegate any more loses the delegation first, then the level must be one the calendar can grant.
    if let (true, Some(u)) = (is_default, &user)
        && level != Level::Delegate
    {
        calshare_write::remove_delegate(r, acct, &u.primary_address).await;
    }
    let grantable = match level {
        Level::AvailabilityOnly | Level::LimitedDetails | Level::FullDetails => true,
        Level::Editor => user.is_some(),
        Level::Delegate => user.is_some() && is_default,
        _ => false,
    };
    if !grantable {
        return Err(());
    }
    // `SharingProviderLocator.GetProvider`: `NoSharingHandlerFoundException` for a recipient that is not a mailbox of the organization.
    let Some(user) = user else { return Err(()) };
    let name = display_name.filter(|n| !n.is_empty()).unwrap_or(&user.display_name).to_owned();
    let target = [Target { address: user.primary_address.clone(), name, level, private }];
    // `ServerStrings.SharingMessageSubject` / `SharingUpdateSubject`; the invitation body is empty.
    let subject = if update { "I've changed permissions on a shared calendar" } else { "You're invited to share this calendar" };
    let (ok, _) = calshare_write::send_invites(r, acct, req, folder, is_default, &target, (subject, &json!({"BodyType": "HTML", "Value": ""}))).await;
    ok.into_iter().next().map(|(_, id)| id).ok_or(())
}

/// `GetSharingInvitations`: the invitations of the consumer calendar sharing. `LocalSharingInvitations` needs the mailbox's NetId (a
/// Microsoft account), which an on-premises mailbox does not have.
/// Boxed here so the caller's frame holds a pointer, not this command's whole future (`calendar_calls_fit_in_a_small_stack`).
pub async fn get_sharing_invitations(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(get_sharing_invitations_inner(r, acct, req)).await
}

async fn get_sharing_invitations_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    invitations_unavailable(r, acct, req, "GetSharingInvitationsResponseMessage").await
}

/// The `BaseCalendarCommand` front of every sharing-invitation command (`GetSharingInvitations`, `UpdateSharingInvitation`,
/// `DeleteSharingInvitation`): the calendar is bound, then `CalendarReference.SharingInvitations` needs the NetId.
pub(crate) async fn invitations_unavailable(r: &Req, acct: &Account, req: &Value, typ: &str) -> Answer {
    let b = body_of(req);
    // `BaseCalendarRequest.Validate`: `InvalidCalendarGuidException` without a calendar id.
    let id = &b["CalendarId"];
    if !id.is_object() || !(id["BaseFolderId"].is_object() || id["Id"].is_string()) {
        return error(typ, "ErrorInvalidRequest", "The request is invalid.");
    }
    if let Err(a) = resolve(r, acct, typ, id).await {
        return a;
    }
    error(typ, "ErrorAccessDenied", "The mailbox does not have a NetId.")
}
