//! Calendar sharing writers of OWA's `service.svc`: `SetCalendarSharingPermissions`, `UpdateCalendarSharingPermissions`,
//! `DeleteCalendarSharingPermissions`, `SendCalendarSharingInvite`, `AddSharedCalendar`, `SetCalendarPublishing` and
//! `SubscribeInternetCalendar`.
//!
//! The on-premises settings
//! (`CalendarSharing.settings.ini`) are all off: no rich HTML sharing message, no local folder of a shared calendar.

use crate::{Req, actions::Answer, ewsjson::{Dom, parse_xml}, navnodes};
use base64::Engine;
use ex_store::{Account, Folder, Trustee, folder_rights as rights};
use serde_json::{Value, json};
use std::collections::HashMap;

const NS: &str = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";

// `CalendarActionError`.
const E_ADD_SHARED_FAILED: i32 = 24;
const E_UNABLE_TO_SUBSCRIBE: i32 = 25;
const E_INVALID_URL: i32 = 28;
const E_CANNOT_SAVE: i32 = 30;
const E_DELEGATE: i32 = 34;
const E_SEND_INVITE: i32 = 35;

fn invalid() -> Answer {
    Answer::Fault("ErrorInvalidRequestException", "The request is invalid.")
}

fn action(ok: bool, code: i32, extra: Vec<(&str, Value)>) -> Answer {
    let mut m = serde_json::Map::new();
    m.insert("WasSuccessful".into(), json!(ok));
    m.insert("ErrorCode".into(), json!(code));
    for (k, v) in extra {
        m.insert(k.into(), v);
    }
    Answer::Json(Value::Object(m))
}

/// `CalendarSharingDetailLevel`, in declaration order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum Level {
    Disabled,
    AvailabilityOnly,
    LimitedDetails,
    FullDetails,
    Editor,
    Delegate,
    Custom,
}

impl Level {
    pub(crate) fn name(self) -> &'static str {
        ["Disabled", "AvailabilityOnly", "LimitedDetails", "FullDetails", "Editor", "Delegate", "Custom"][self as usize]
    }
    /// `Enum.TryParse` (case sensitive).
    pub(crate) fn parse(s: &str) -> Option<Level> {
        [Level::Disabled, Level::AvailabilityOnly, Level::LimitedDetails, Level::FullDetails, Level::Editor, Level::Delegate, Level::Custom].into_iter().find(|l| l.name() == s)
    }
}

/// `PermissionLevel` of the rights (`Permission.GetPermissionLevel`): 0 None .. 9 Custom.
pub(crate) fn role(r: u32) -> u8 {
    let fb = rights::FREE_BUSY_SIMPLE | rights::FREE_BUSY_DETAILED;
    let base = r & !fb;
    match base {
        0 | 0x200 | 0x400 | 0x600 => {
            if r == base {
                0
            } else {
                9
            }
        }
        0x7FB | 0x5FB => 1,
        0x4FB => 2,
        0x47B => 3,
        0x49B => 4,
        0x41B => 5,
        0x413 => 6,
        0x401 => 7,
        0x402 => 8,
        _ => 9,
    }
}

/// `CalendarSharingPermissionsUtils.ShouldSkipPermission` for an internal user.
pub(crate) fn should_skip(r: u32, is_default: bool) -> bool {
    let lvl = role(r);
    if !is_default {
        return lvl != 7 && lvl != 3;
    }
    match lvl {
        7 | 3 => false,
        9 | 0 => r & (rights::FREE_BUSY_SIMPLE | rights::FREE_BUSY_DETAILED) == 0,
        _ => true,
    }
}

/// `CalendarSharingPermissionsUtils.GetSharingDetailLevelFromPermissionLevel` for an internal user: the level and
/// `canViewPrivateItems`; `None` when OWA does not manage the entry.
pub(crate) fn level_of(r: u32, is_default: bool, delegate: Option<bool>) -> Option<(Level, bool)> {
    if r & rights::EDIT_ANY != 0 {
        return Some(match (is_default, delegate) {
            (true, Some(p)) => (Level::Delegate, p),
            _ => (Level::Editor, false),
        });
    }
    if r & rights::READ_ANY != 0 {
        return Some((Level::FullDetails, false));
    }
    if is_default && r & rights::FREE_BUSY_DETAILED != 0 {
        return Some((Level::LimitedDetails, false));
    }
    if is_default && r & rights::FREE_BUSY_SIMPLE != 0 {
        return Some((Level::AvailabilityOnly, false));
    }
    None
}

/// The rights `SharingProviderHandlerInternal.InternalPerformInvitation` + `FolderPermissionContext.AddOrChangePermission`
/// store for a calendar: the permission level's rights plus free/busy, `Visible` added with free/busy.
fn rights_for(l: Level) -> u32 {
    let vis = rights::VISIBLE;
    match l {
        Level::AvailabilityOnly => vis | rights::FREE_BUSY_SIMPLE,
        Level::LimitedDetails => vis | rights::FREE_BUSY_SIMPLE | rights::FREE_BUSY_DETAILED,
        Level::FullDetails => rights::ROLE_REVIEWER | vis | rights::FREE_BUSY_SIMPLE | rights::FREE_BUSY_DETAILED,
        _ => rights::ROLE_EDITOR | vis | rights::FREE_BUSY_SIMPLE | rights::FREE_BUSY_DETAILED,
    }
}

// ------------------------------------------------------------------------------------------------ delegates

fn find_all<'a>(d: &'a Dom, name: &str, out: &mut Vec<&'a Dom>) {
    if d.name == name {
        out.push(d);
    }
    for c in &d.children {
        find_all(c, name, out);
    }
}

fn first<'a>(d: &'a Dom, name: &str) -> Option<&'a Dom> {
    let mut v = Vec::new();
    find_all(d, name, &mut v);
    v.into_iter().next()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The delegates of the mailbox (lower case address -> `ViewPrivateItems`) and the meeting request delivery option as
/// `DeliverMeetingRequestsType` (`Core.Types`: None 0, DelegatesOnly 1, DelegatesAndMe 2, DelegatesAndSendInformationToMe 3,
/// NoForward 4).
pub(crate) struct Delegates {
    pub users: HashMap<String, bool>,
    pub delivery: i32,
}

async fn ews_xml(r: &Req, acct: &Account, body: String) -> Option<Dom> {
    let out = ex_ews::run_operation(r.state.clone(), acct.clone(), "Exchange2016", body.as_bytes()).await.ok()?;
    parse_xml(&out).ok()
}

pub(crate) fn delivery_number(s: &str) -> i32 {
    match s {
        "DelegatesOnly" => 1,
        "DelegatesAndMe" => 2,
        "DelegatesAndSendInformationToMe" => 3,
        "NoForward" => 4,
        _ => 0,
    }
}

fn ok(d: &Option<Dom>) -> bool {
    d.as_ref().is_some_and(|d| d.attr("ResponseClass") == Some("Success") && {
        let mut m = Vec::new();
        find_all(d, "DelegateUserResponseMessageType", &mut m);
        m.iter().all(|x| x.attr("ResponseClass") == Some("Success"))
    })
}

pub(crate) async fn delegates(r: &Req, acct: &Account) -> Delegates {
    let xml = format!("<m:GetDelegate {NS} IncludePermissions=\"false\"><m:Mailbox><t:EmailAddress>{}</t:EmailAddress></m:Mailbox></m:GetDelegate>", esc(&acct.primary_address));
    let mut users = HashMap::new();
    let mut delivery = 1;
    if let Some(d) = ews_xml(r, acct, xml).await {
        let mut list = Vec::new();
        find_all(&d, "DelegateUser", &mut list);
        for u in list {
            let Some(a) = first(u, "PrimarySmtpAddress") else { continue };
            let private = first(u, "ViewPrivateItems").is_some_and(|p| p.text.trim() == "true");
            users.insert(a.text.trim().to_ascii_lowercase(), private);
        }
        if let Some(x) = first(&d, "DeliverMeetingRequests") {
            delivery = delivery_number(x.text.trim());
        }
    }
    Delegates { users, delivery }
}

fn user_xml(address: &str, private: bool, with_permission: bool) -> String {
    let perm = if with_permission { "<t:DelegatePermissions><t:CalendarFolderPermissionLevel>Editor</t:CalendarFolderPermissionLevel></t:DelegatePermissions><t:ReceiveCopiesOfMeetingMessages>true</t:ReceiveCopiesOfMeetingMessages>" } else { "" };
    format!("<t:DelegateUser><t:UserId><t:PrimarySmtpAddress>{}</t:PrimarySmtpAddress></t:UserId>{perm}<t:ViewPrivateItems>{private}</t:ViewPrivateItems></t:DelegateUser>", esc(address))
}

fn principal(acct: &Account) -> String {
    format!("<m:Mailbox><t:EmailAddress>{}</t:EmailAddress></m:Mailbox>", esc(&acct.primary_address))
}

/// `AddDelegateWithCalendarEditorPermission` (Calendar Editor, copies of meeting messages, view private as asked); the first
/// delegate also turns the delivery option to `DelegatesAndSendInformationToMe`.
async fn add_delegate(r: &Req, acct: &Account, address: &str, private: bool, first_delegate: bool) -> bool {
    let rule = if first_delegate { "<m:DeliverMeetingRequests>DelegatesAndSendInformationToMe</m:DeliverMeetingRequests>" } else { "" };
    let xml = format!("<m:AddDelegate {NS}>{}<m:DelegateUsers>{}</m:DelegateUsers>{rule}</m:AddDelegate>", principal(acct), user_xml(address, private, true));
    ok(&ews_xml(r, acct, xml).await)
}

pub(crate) async fn remove_delegate(r: &Req, acct: &Account, address: &str) -> bool {
    let xml = format!("<m:RemoveDelegate {NS}>{}<m:UserIds><t:UserId><t:PrimarySmtpAddress>{}</t:PrimarySmtpAddress></t:UserId></m:UserIds></m:RemoveDelegate>", principal(acct), esc(address));
    ok(&ews_xml(r, acct, xml).await)
}

async fn set_private(r: &Req, acct: &Account, address: &str, private: bool) -> bool {
    let xml = format!("<m:UpdateDelegate {NS}>{}<m:DelegateUsers>{}</m:DelegateUsers></m:UpdateDelegate>", principal(acct), user_xml(address, private, false));
    ok(&ews_xml(r, acct, xml).await)
}

pub(crate) async fn set_delivery(r: &Req, acct: &Account, option: i32) -> bool {
    let name = ["", "DelegatesOnly", "DelegatesAndMe", "DelegatesAndSendInformationToMe", "NoForward"].get(option as usize).copied().unwrap_or_default();
    if name.is_empty() {
        return true;
    }
    let xml = format!("<m:UpdateDelegate {NS}>{}<m:DeliverMeetingRequests>{name}</m:DeliverMeetingRequests></m:UpdateDelegate>", principal(acct));
    ok(&ews_xml(r, acct, xml).await)
}

// ------------------------------------------------------------------------------------------------ helpers

/// The calendar folder named by an EWS folder id, and whether it is the default calendar.
pub(crate) async fn calendar(r: &Req, acct: &Account, id: &str) -> Option<(Folder, bool)> {
    let fid = ex_ews::EwsIds::new(acct).folder_store_id(id)?;
    let folder = r.state.store.folder(acct.id, fid).await.ok()?;
    if !folder.folder_class.to_ascii_lowercase().starts_with("ipf.appointment") {
        return None;
    }
    let default = r.state.store.folder_by_role(acct.id, ex_store::FolderRole::Calendar).await.is_ok_and(|c| c.id == fid);
    Some((folder, default))
}

fn id_of(v: &Value) -> Option<&str> {
    v.get("Id").and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn level_of_value(v: &Value) -> Option<Level> {
    Level::parse(v.as_str().filter(|s| !s.is_empty())?)
}

/// A delivery option member: the enum's number or name.
fn option_of(v: &Value) -> i32 {
    match v {
        Value::Number(n) => n.as_i64().unwrap_or(0) as i32,
        Value::String(s) => delivery_number(s),
        _ => 0,
    }
}

pub(crate) struct Target {
    pub(crate) address: String,
    pub(crate) name: String,
    pub(crate) level: Level,
    pub(crate) private: bool,
}

// ------------------------------------------------------------------------------------------------ invitations

/// What `SharingContext.SerializeToMessageAndGetMetadata` writes: `sharing_metadata.xml` of an invitation to an internal
/// recipient (provider `ms-exchange-internal`).
fn metadata_xml(r: &Req, acct: &Account, folder: &Folder, primary: bool, recipient: &str) -> String {
    let identity = ex_rules::ids::MailboxIdentity::new(acct.id, &acct.primary_address, &acct.display_name, &r.state.config.hostname);
    let hex = |b: Vec<u8>| b.iter().map(|x| format!("{x:02X}")).collect::<String>();
    let folder_id = hex(identity.folder_entry_id(ex_rules::ids::fid_for_folder_row(folder.id)));
    let mailbox_id = hex(identity.store_entry_id());
    let initiator = hex(identity.address_book_entry_id());
    let title = if primary { String::new() } else { format!("<Title>{}</Title>", esc(&folder.display_name)) };
    format!(
        "<?xml version=\"1.0\"?><SharingMessage xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\" xmlns=\"http://schemas.microsoft.com/sharing/2008\"><DataType>calendar</DataType><Initiator><Name>{}</Name><SmtpAddress>{}</SmtpAddress><EntryId>{initiator}</EntryId></Initiator><Invitation>{title}<Providers><Provider Type=\"ms-exchange-internal\" TargetRecipients=\"{}\"><FolderId xmlns=\"http://schemas.microsoft.com/exchange/sharing/2008\">{folder_id}</FolderId><MailboxId xmlns=\"http://schemas.microsoft.com/exchange/sharing/2008\">{mailbox_id}</MailboxId></Provider></Providers></Invitation></SharingMessage>",
        esc(&acct.display_name),
        esc(&acct.primary_address),
        esc(recipient)
    )
}

/// `SharingMessageItem.CreatePlainTextBodyPrefixFromE15` (the text with `RichFormatSharingMessages` off), en-US.
fn body_prefix(acct: &Account, folder: &Folder, primary: bool) -> String {
    let who = format!("{} ({})", acct.display_name, acct.primary_address);
    let first = if primary { format!("{who} has invited you to view his or her Microsoft Exchange Calendar.") } else { format!("{who} has invited you to view his or her '{}' Calendar.", folder.display_name) };
    format!("{first}\r\n\r\nFor instructions on how to view shared folders on Exchange, see the following article:\r\n\r\nhttp://go.microsoft.com/fwlink/?LinkId=57561\r\n")
}

/// `SendCalendarSharingInvite.Execute` for the validated recipients: the delegate bookkeeping, the permission
/// (`InternalPerformInvitation`) and the `IPM.Sharing` message. Returns the successes (address, invitation id) and failures.
pub(crate) async fn send_invites(r: &Req, acct: &Account, req: &Value, folder: &Folder, is_default: bool, targets: &[Target], (subject, body): (&str, &Value)) -> (Vec<(String, String)>, Vec<(String, String)>) {
    let mut ok_list = Vec::new();
    let mut failed = Vec::new();
    let store = &r.state.store;
    for t in targets {
        let res: Result<String, String> = async {
            let Some(user) = store.account_by_address(&t.address.to_ascii_lowercase()).await.ok().flatten() else {
                return Err("Couldn't find a sharing provider that supports sharing with the recipients.".to_owned());
            };
            let current = if is_default { Some(delegates(r, acct).await) } else { None };
            let is_delegate = current.as_ref().is_some_and(|d| d.users.contains_key(&user.primary_address.to_ascii_lowercase()));
            if is_default && t.level != Level::Delegate && is_delegate {
                remove_delegate(r, acct, &user.primary_address).await;
            }
            match t.level {
                Level::AvailabilityOnly | Level::LimitedDetails | Level::FullDetails | Level::Editor => {}
                Level::Delegate => {
                    if !is_delegate {
                        let first = current.as_ref().is_some_and(|d| d.users.is_empty());
                        add_delegate(r, acct, &user.primary_address, t.private, first).await;
                    }
                }
                other => return Err(format!("A calendar sharing invite with sharing level '{}' is not supported!", other.name())),
            }
            store.set_folder_ace(folder.id, Trustee::Account(user.id), rights_for(t.level)).await.map_err(|e| e.to_string())?;
            let (html, value) = (body["BodyType"].as_str() == Some("HTML"), body["Value"].as_str().unwrap_or_default());
            let prefix = body_prefix(acct, folder, is_default);
            let text = if html { format!("<html><body><div>{}</div>{value}</body></html>", esc(&prefix).replace("\r\n", "<br>")) } else { format!("{prefix}{value}") };
            let xml = metadata_xml(r, acct, folder, is_default, &user.primary_address);
            let item = json!({"__type": "Message:#Exchange", "ItemClass": "IPM.Sharing", "Subject": subject,
                "Body": {"__type": "BodyContentType:#Exchange", "BodyType": if html { "HTML" } else { "Text" }, "Value": text},
                "ToRecipients": [{"__type": "EmailAddressWrapper:#Exchange", "Name": t.name, "EmailAddress": user.primary_address, "RoutingType": "SMTP", "MailboxType": "Mailbox"}],
                "Attachments": [{"__type": "FileAttachment:#Exchange", "Name": "sharing_metadata.xml", "ContentType": "application/x-sharing-metadata-xml",
                    "Content": base64::engine::general_purpose::STANDARD.encode(xml)}]});
            let call = json!({"Header": req.get("Header").cloned().unwrap_or_else(|| json!({"RequestServerVersion": "Exchange2013"})), "Body": {"MessageDisposition": "SendAndSaveCopy", "Items": [item]}});
            let v = Box::pin(crate::service::run_ews(&r.state, acct, "CreateItem", &call)).await.map_err(|(_, m)| m)?;
            if v.pointer("/Body/ResponseMessages/Items/0/ResponseClass") == Some(&json!("Error")) {
                return Err(v.pointer("/Body/ResponseMessages/Items/0/MessageText").and_then(Value::as_str).unwrap_or("The message could not be sent.").to_owned());
            }
            // `PermissionSecurityPrincipal.IndexString`: the id the permission list shows for the user.
            Ok(ex_core::ids::legacy_dn(&user.primary_address))
        }
        .await;
        match res {
            Ok(id) => ok_list.push((t.address.clone(), id)),
            Err(m) => failed.push((t.address.clone(), m)),
        }
    }
    (ok_list, failed)
}

fn invite_answer(ok_list: Vec<(String, String)>, failed: Vec<(String, String)>) -> Answer {
    action(
        true,
        0,
        vec![
            ("SuccessResponses", json!(ok_list.iter().map(|(a, _)| a).collect::<Vec<_>>())),
            ("InvitationIds", json!(ok_list.iter().map(|(_, i)| i).collect::<Vec<_>>())),
            ("FailureResponses", json!(failed.iter().map(|(a, m)| json!({"Recipient": a, "Error": m})).collect::<Vec<_>>())),
        ],
    )
}

/// `SendCalendarSharingInviteCommand` (`CalendarShareInviteRequest.ValidateRequest`: calendar id, body, subject and 1..50
/// recipients with a known detail level and a parsable address).
pub async fn send_calendar_sharing_invite(r: &Req, acct: &Account, req: &Value) -> Answer {
    let q = &req["request"];
    let (Some(id), Some(list), true, Some(subject)) = (id_of(&q["CalendarId"]), q["SharingRecipients"].as_array().filter(|l| !l.is_empty() && l.len() <= 50), q["Body"].is_object(), q["Subject"].as_str()) else { return invalid() };
    let mut targets = Vec::new();
    for t in list {
        let (Some(level), Some(address)) = (level_of_value(&t["DetailLevel"]), t["EmailAddress"]["EmailAddress"].as_str().filter(|a| a.contains('@') && !a.contains(' '))) else { return invalid() };
        targets.push(Target { address: address.to_owned(), name: t["EmailAddress"]["Name"].as_str().unwrap_or_default().to_owned(), level, private: t["ViewPrivateAppointments"].as_bool().unwrap_or(false) });
    }
    let Some((folder, is_default)) = calendar(r, acct, id).await else { return invalid() };
    let (ok_list, failed) = send_invites(r, acct, req, &folder, is_default, &targets, (subject, &q["Body"])).await;
    invite_answer(ok_list, failed)
}

// ------------------------------------------------------------------------------------------------ permissions

/// `SetCalendarSharingPermissions`: the client's list replaces what OWA manages of the permission table: entries it left out
/// are removed (a delegate is removed as a delegate), changed levels are granted again with an invitation message.
pub async fn set_permissions(r: &Req, acct: &Account, req: &Value) -> Answer {
    let q = &req["request"];
    let Some(id) = id_of(&q["CalendarId"]) else { return invalid() };
    let list: Vec<Value> = q["Recipients"].as_array().cloned().unwrap_or_default();
    let mut wanted: HashMap<String, (Level, bool)> = HashMap::new();
    for t in &list {
        let from_table = t["FromPermissionsTable"].as_bool().unwrap_or(false);
        let ident = t["ID"].as_str().unwrap_or_default();
        let Some(level) = level_of_value(&t["CurrentDetailLevel"]) else { return invalid() };
        if from_table && ident.is_empty() {
            return invalid();
        }
        if from_table {
            wanted.insert(ident.to_owned(), (level, t["ViewPrivateAppointments"].as_bool().unwrap_or(false)));
        }
    }
    let Some((folder, is_default)) = calendar(r, acct, id).await else { return invalid() };
    let store = &r.state.store;
    let acl = store.folder_acl(folder.id).await.unwrap_or_default();
    let dels = if is_default { delegates(r, acct).await } else { Delegates { users: HashMap::new(), delivery: 1 } };
    let mut people = Vec::new();
    for ace in &acl {
        let Trustee::Account(uid) = ace.trustee else { continue };
        if let Ok(u) = store.account(uid).await {
            people.push((ace.rights, u));
        }
    }
    // `RevokeDeletedDelegateUsersPermission`: a delegate the client dropped.
    let mut dropped_delegates = Vec::new();
    if is_default {
        for (_, u) in &people {
            if !wanted.contains_key(&ex_core::ids::legacy_dn(&u.primary_address)) && dels.users.contains_key(&u.primary_address.to_ascii_lowercase()) {
                if !remove_delegate(r, acct, &u.primary_address).await {
                    return action(false, E_DELEGATE, vec![]);
                }
                dropped_delegates.push(u.primary_address.clone());
            }
        }
    }
    let (mut remove, mut changed, mut private, mut any_delegate) = (Vec::new(), Vec::new(), Vec::new(), false);
    for (rt, u) in &people {
        if should_skip(*rt, is_default) {
            continue;
        }
        let key = ex_core::ids::legacy_dn(&u.primary_address);
        let Some(&(level, view)) = wanted.get(&key) else {
            remove.push(u.clone());
            continue;
        };
        // The policy maximum of an internal user: Delegate on the default calendar, Editor otherwise.
        let max = if is_default { Level::Delegate } else { Level::Editor };
        let level = level.min(max);
        let delegate = dels.users.get(&u.primary_address.to_ascii_lowercase()).copied();
        let Some((current, can_private)) = level_of(*rt, is_default, delegate) else { continue };
        if current != level {
            changed.push(Target { address: u.primary_address.clone(), name: u.display_name.clone(), level, private: view });
        } else if is_default && level == Level::Delegate && can_private != view {
            private.push((u.primary_address.clone(), view));
        }
        any_delegate |= level == Level::Delegate;
    }
    for u in &remove {
        if dropped_delegates.contains(&u.primary_address) {
            continue;
        }
        let _ = store.remove_folder_ace(folder.id, Trustee::Account(u.id)).await;
    }
    for (a, v) in &private {
        if !set_private(r, acct, a, *v).await {
            return action(false, E_DELEGATE, vec![]);
        }
    }
    if !changed.is_empty() {
        // `SharingUpdateSubject`.
        let (_, failed) = send_invites(r, acct, req, &folder, is_default, &changed, ("I've changed permissions on a shared calendar", &json!({"BodyType": "HTML", "Value": ""}))).await;
        if !failed.is_empty() {
            return action(false, E_SEND_INVITE, vec![]);
        }
    }
    if is_default && any_delegate {
        let option = option_of(&q["SelectedDeliveryOption"]);
        if option != dels.delivery && !set_delivery(r, acct, option).await {
            return action(false, E_CANNOT_SAVE, vec![]);
        }
    }
    action(true, 0, vec![])
}

fn json_ok() -> Answer {
    Answer::Json(json!({"Header": {"ServerVersionInfo": crate::calendar::server_version_info()}, "Body": {"ResponseCode": "NoError", "ResponseClass": "Success"}}))
}

fn json_err(code: &str, text: &str) -> Answer {
    Answer::Json(json!({"Header": {"ServerVersionInfo": crate::calendar::server_version_info()}, "Body": {"MessageText": text, "ResponseCode": code, "ResponseClass": "Error"}}))
}

/// The permission entry of the user whose `PermissionSecurityPrincipal.IndexString` is `ident` (an exact match).
async fn find_user(r: &Req, folder: &Folder, ident: &str) -> Option<(u32, ex_store::Account)> {
    for ace in r.state.store.folder_acl(folder.id).await.unwrap_or_default() {
        let Trustee::Account(uid) = ace.trustee else { continue };
        if let Ok(u) = r.state.store.account(uid).await
            && ex_core::ids::legacy_dn(&u.primary_address) == ident
        {
            return Some((ace.rights, u));
        }
    }
    None
}

/// `UpdateCalendarSharingPermissionsCommand`: one user to a new level (clamped to the maximum), with the invitation message,
/// or only the view-private flag of a delegate.
pub async fn update_permissions(r: &Req, acct: &Account, req: &Value) -> Answer {
    let b = &req["Body"];
    let (Some(id), Some(level)) = (id_of(&b["CalendarId"]), b["detailLevel"].as_str().and_then(Level::parse)) else { return invalid() };
    let Some((folder, is_default)) = calendar(r, acct, id).await else { return invalid() };
    let Some((rt, user)) = find_user(r, &folder, b["ID"].as_str().unwrap_or_default()).await else {
        return json_err("ErrorInternalServerError", "The user was not found.");
    };
    let level = level.min(if is_default { Level::Delegate } else { Level::Editor });
    let dels = if is_default { delegates(r, acct).await } else { Delegates { users: HashMap::new(), delivery: 1 } };
    let delegate = dels.users.get(&user.primary_address.to_ascii_lowercase()).copied();
    let (current, can_private) = level_of(rt, is_default, delegate).unwrap_or((Level::AvailabilityOnly, false));
    if current != level {
        let t = [Target { address: user.primary_address.clone(), name: user.display_name.clone(), level, private: can_private }];
        let (_, failed) = send_invites(r, acct, req, &folder, is_default, &t, ("I've changed permissions on a shared calendar", &json!({"BodyType": "HTML", "Value": ""}))).await;
        if !failed.is_empty() {
            return json_err("ErrorInternalServerError", "An error occurred while setting permissions and sending the calendar sharing invitation.");
        }
    } else if is_default && level == Level::Delegate && can_private != b["privateAppointments"].as_bool().unwrap_or(false) {
        set_private(r, acct, &user.primary_address, b["privateAppointments"].as_bool().unwrap_or(false)).await;
    }
    json_ok()
}

/// `DeleteCalendarSharingPermissionsCommand`: a delegate on the default calendar is removed as a delegate, anything else loses
/// its permission entry.
pub async fn delete_permissions(r: &Req, acct: &Account, req: &Value) -> Answer {
    let b = &req["Body"];
    let Some(id) = id_of(&b["CalendarId"]) else { return invalid() };
    let Some((folder, is_default)) = calendar(r, acct, id).await else { return invalid() };
    let Some((rt, user)) = find_user(r, &folder, b["ID"].as_str().unwrap_or_default()).await else {
        return json_err("ErrorInternalServerError", "The user was not found.");
    };
    if is_default {
        let dels = delegates(r, acct).await;
        let delegate = dels.users.get(&user.primary_address.to_ascii_lowercase()).copied();
        if level_of(rt, true, delegate).is_some_and(|(l, _)| l == Level::Delegate) {
            remove_delegate(r, acct, &user.primary_address).await;
            return json_ok();
        }
    }
    if r.state.store.remove_folder_ace(folder.id, Trustee::Account(user.id)).await.is_err() {
        return json_err("ErrorInternalServerError", "The folder couldn't be saved. ");
    }
    json_ok()
}

// ------------------------------------------------------------------------------------------------ AddSharedCalendar

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim().as_bytes();
    s.len().is_multiple_of(2).then(|| s.chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect::<Option<Vec<u8>>>())?
}

/// `AddSharedCalendar`: accepts the invitation of an `IPM.Sharing` message by adding the sharer's calendar to the "Other
/// calendars" group (`CalendaringContainer.AddSharedCalendarFromSharingMessage`). `InternalSharingLocalFolderCreation` is off
/// on premises, so no folder is made: the group entry points at the sharer's calendar. An entry that exists is reused.
pub async fn add_shared_calendar(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(mid) = id_of(&req["request"]["MessageId"]) else { return invalid() };
    match accept_sharing_message(r, acct, req, mid).await {
        Ok(n) => action(true, 0, vec![("NewCalendarEntryId", json!({"Id": ex_ews::EwsIds::new(acct).item(n.item), "ChangeKey": ex_ews::EwsIds::new(acct).item_change_key(n.modseq)}))]),
        Err(Accept::Invalid) => invalid(),
        Err(Accept::Failed) => action(false, E_ADD_SHARED_FAILED, vec![]),
    }
}

/// Why `accept_sharing_message` did not make an entry.
pub(crate) enum Accept {
    /// The message does not exist or is not a calendar sharing invitation of the internal provider.
    Invalid,
    /// `FailedToAddSharedCalendarException`: no entry could be made.
    Failed,
}

/// `AddSharedCalendarFromSharingMessage` / `SharingMessages.Accept`: the entry of the sharer's calendar in the "Other calendars"
/// group (an existing entry is reused).
pub(crate) async fn accept_sharing_message(r: &Req, acct: &Account, req: &Value, mid: &str) -> Result<navnodes::Node, Accept> {
    let Some(item) = ex_ews::EwsIds::new(acct).item_store_id(mid) else { return Err(Accept::Invalid) };
    let Ok(msg) = r.state.store.item(acct.id, item).await else { return Err(Accept::Invalid) };
    // `SharingMessageItem.Bind` wants class IPM.Sharing; exmail's delivery keeps the class of a message only when its content type
    // says so (ex-smtp promotes a delivered sharing message to IPM.Note), so the metadata attachment decides.
    let _ = &msg;
    let Some(meta) = sharing_metadata(r, acct, req, mid).await else { return Err(Accept::Invalid) };
    let Some(doc) = parse_xml(&meta).ok() else { return Err(Accept::Invalid) };
    let (Some(datatype), Some(inv)) = (first(&doc, "DataType"), first(&doc, "Invitation")) else { return Err(Accept::Invalid) };
    let mut providers = Vec::new();
    find_all(inv, "Provider", &mut providers);
    if datatype.text.trim() != "calendar" {
        return Err(Accept::Invalid);
    }
    let Some(p) = providers.into_iter().find(|p| p.attr("Type") == Some("ms-exchange-internal")) else { return Err(Accept::Invalid) };
    let primary = first(inv, "Title").is_none();
    let initiator = first(&doc, "Initiator");
    let smtp = initiator.and_then(|i| first(i, "SmtpAddress")).map(|d| d.text.trim().to_owned()).unwrap_or_default();
    let sharer_name = initiator.and_then(|i| first(i, "Name")).map(|d| d.text.trim().to_owned()).unwrap_or_default();
    // `initiatorUser == null`: the sharer has to be a user of this organization.
    let Ok(Some(sharer)) = r.state.store.account_by_address(&smtp.to_ascii_lowercase()).await else { return Err(Accept::Failed) };
    let Some(nodes) = navnodes::Nodes::open(&r.state, acct).await else { return Err(Accept::Failed) };
    let remote = if primary {
        navnodes::SharedRef::Primary { sharer_abeid: ex_rules::ids::address_book_entry_id(&ex_core::ids::legacy_dn(&sharer.primary_address)) }
    } else {
        let (Some(folder_id), Some(mailbox_id)) = (first(p, "FolderId").and_then(|d| unhex(&d.text)), first(p, "MailboxId").and_then(|d| unhex(&d.text))) else { return Err(Accept::Invalid) };
        navnodes::SharedRef::Secondary { store_entry_id: mailbox_id, folder_entry_id: folder_id }
    };
    match nodes.find_shared_entry(&remote).await {
        Some(n) => Ok(n),
        None => {
            // `SharingProvider.ChooseSharedCalendarName`.
            let title = first(inv, "Title").map(|d| d.text.trim().to_owned()).unwrap_or_default();
            let owner = if primary { if sharer_name.is_empty() { smtp.clone() } else { sharer_name } } else { String::new() };
            let name = [owner, title, "Calendar".to_owned()].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
            nodes.create_shared_entry(&name, &remote).await.ok_or(Accept::Failed)
        }
    }
}

/// The `sharing_metadata.xml` attachment of a sharing message, through the EWS attachment operations.
async fn sharing_metadata(r: &Req, acct: &Account, req: &Value, mid: &str) -> Option<String> {
    let header = req.get("Header").cloned().unwrap_or_else(|| json!({"RequestServerVersion": "Exchange2013"}));
    let get = json!({"Header": header, "Body": {"ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "Attachments"}]}, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": mid}]}});
    let v = Box::pin(crate::service::run_ews(&r.state, acct, "GetItem", &get)).await.ok()?;
    let atts = v.pointer("/Body/ResponseMessages/Items/0/Items/0/Attachments")?.as_array()?.clone();
    for a in atts {
        if a["Name"].as_str().is_none_or(|n| !n.eq_ignore_ascii_case("sharing_metadata.xml")) {
            continue;
        }
        let aid = a["AttachmentId"]["Id"].as_str()?;
        let call = json!({"Header": req.get("Header").cloned().unwrap_or_else(|| json!({"RequestServerVersion": "Exchange2013"})), "Body": {"AttachmentIds": [{"__type": "AttachmentIdType:#Exchange", "Id": aid}]}});
        let got = Box::pin(crate::service::run_ews(&r.state, acct, "GetAttachment", &call)).await.ok()?;
        let content = got.pointer("/Body/ResponseMessages/Items/0/Attachments/0/Content")?.as_str()?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(content).ok()?;
        return String::from_utf8(bytes).ok();
    }
    None
}

// ------------------------------------------------------------------------------------------------ publishing

/// `SetCalendarPublishing`: stopping a calendar that is not published is a success. Publishing needs the anonymous OWA virtual
/// directory (`OwaAnonymousVdirLocater.GetOwaVdirUrl`), which exmail does not have, so it fails as the command does there: an
/// unhandled exception, an internal server error fault.
pub async fn set_calendar_publishing(r: &Req, acct: &Account, req: &Value) -> Answer {
    let q = &req["request"];
    let Some(id) = id_of(&q["CalendarId"]) else { return invalid() };
    let publish = q["Publish"].as_bool().unwrap_or(false);
    if publish && !q["DetailLevel"].as_str().is_some_and(|d| ["Disabled", "AvailabilityOnly", "LimitedDetails", "FullDetails", "Editor"].contains(&d)) {
        return invalid();
    }
    let Some(_) = calendar(r, acct, id).await else { return invalid() };
    if publish {
        return Answer::Fault("InvalidOperationException", "An internal server error occurred. Try again later.");
    }
    action(true, 0, vec![("BrowseUrl", Value::Null), ("ICalUrl", Value::Null), ("CurrentDetailLevel", Value::Null), ("MaxDetailLevel", Value::Null)])
}

/// `SubscribeInternetCalendar`: validation as `SubscribeInternetCalendarRequest.ValidateRequest` and the command's URL check.
/// exmail has no calendar subscription engine (no outbound iCal fetch), which Exchange answers as
/// `CalendarActionUnableToSubscribeToCalendar` ("your account isn't set up to allow calendars to be added from the Internet").
pub async fn subscribe_internet_calendar(_r: &Req, _acct: &Account, req: &Value) -> Answer {
    let q = &req["request"];
    let Some(url) = q["ICalUrl"].as_str() else { return invalid() };
    if q["ParentGroupGuid"].as_str().and_then(|g| uuid::Uuid::parse_str(g).ok()).is_none() {
        return Answer::Fault("ErrorInvalidIdException", "The specified object id is invalid.");
    }
    // `new Uri(url)` and `SharingDataType` checks: an absolute http(s)/webcal URL.
    let ok = ["http://", "https://", "webcal://"].iter().any(|p| url.len() > p.len() && url[..p.len()].eq_ignore_ascii_case(p)) && !url.contains(' ');
    if !ok {
        return action(false, E_INVALID_URL, vec![("FolderId", Value::Null), ("CalendarEntryId", Value::Null)]);
    }
    action(false, E_UNABLE_TO_SUBSCRIBE, vec![("FolderId", Value::Null), ("CalendarEntryId", Value::Null)])
}
