//! EWS operations. Each handler receives the request element and returns the complete response element.

pub mod addins;
pub mod extension;
pub mod attach;
pub mod attach_inline;
pub mod availability;
pub mod conversation;
pub mod conversation_action;
pub mod delegate;
pub mod directory;
pub mod folders;
pub mod forward_meeting;
pub(crate) mod retention_tag;
pub mod items;
pub mod junk;
pub mod mailtips;
pub mod meeting;
pub mod meeting_times;
pub mod misc;
pub mod notify;
pub mod people;
pub mod photo;
pub mod query;
pub mod approval;
pub mod respond;
pub mod rules;
pub mod search;
pub mod sharing;
pub mod reminders;
pub mod sync;
pub mod transfer;
pub mod userconfig;

use crate::{
    Ctx,
    error::{EwsError, R},
    xml::{NS_M, NS_T, Node, Out},
};

/// All operations in `Services.wsdl`; those without a handler answer with `ErrorInvalidOperation`.
const KNOWN_OPS: &str = "AddDelegate AddDistributionGroupToImList AddImContactToGroup AddImGroup AddNewImContactToGroup \
AddNewTelUriContactToGroup AddTag ApplyConversationAction ArchiveItem GetClientExtension SetClientExtension ConvertId CopyFolder CopyItem CreateAttachment \
CreateFolder CreateFolderPath CreateItem CreateManagedFolder CreateMeetingInstance CreateMeetingSpace CreateUserConfiguration \
DeleteAttachment DeleteFolder DeleteItem DeleteMeetingInstance DeleteMeetingSpace DeleteSearchSuggestion DeleteUserConfiguration \
DisableApp DisconnectPhoneCall EmptyFolder EndSearchSession ExecuteSearch ExpandDL ExportItems FindAvailableMeetingTimes \
FindConversation FindFolder FindItem FindMeetingSpaceByJoinUrl FindMeetingTimeCandidates FindMessageTrackingReport FindPeople \
FindTags GetAppManifests GetAppMarketplaceUrl GetAttachment GetClientAccessToken GetConversationItems GetDelegate \
GetDiscoverySearchConfiguration GetEvents GetFolder GetHoldOnMailboxes GetImItemList GetImItems GetInboxRules GetItem \
GetLastPrivateCatalogUpdate GetMailTips GetMeetingInstance GetMeetingSpace GetMessageTrackingReport GetNonIndexableItemDetails \
GetNonIndexableItemStatistics GetPasswordExpirationDate GetPersona GetPhoneCallInformation GetPrivateCatalogAddIns GetRoomLists \
GetReminders GetRooms GetSearchableMailboxes GetSearchSuggestions GetServerTimeZones GetServiceConfiguration GetSharingFolder \
GetSharingMetadata GetSpecificUserConfiguration GetStreamingEvents GetUserAvailability GetUserConfiguration GetUserOofSettings \
GetUserPhoto GetUserRetentionPolicyTags HideTag InstallApp MarkAllItemsAsRead MarkAsJunk MoveFolder MoveItem PerformReminderAction PlayOnPhone \
RefreshSharingFolder RemoveContactFromImList RemoveDelegate RemoveDistributionGroupFromImList RemoveImContactFromGroup \
RemoveImGroup ReportMessage ResolveNames SearchMailboxes SendItem SetHoldOnMailboxes SetImGroup SetImListMigrationCompleted \
SetTeamMailbox SetUserOofSettings SetUserPhoto StartSearchSession Subscribe SyncFolderHierarchy SyncFolderItems UninstallApp \
UnpinTeamMailbox Unsubscribe UpdateDelegate UpdateFolder UpdateInboxRules UpdateItem UpdateItemInRecoverableItems \
UpdateMeetingInstance UpdateMeetingSpace UpdateUserConfiguration UploadItems";

/// Exchange resolves a recipient given as `RoutingType` EX (a legacy DN, as EWS reports directory recipients of Sent Items) to
/// the directory object, so a reply to such an address reaches the mailbox. exmail addresses mail by SMTP address: the EX
/// mailboxes of a request are rewritten to the SMTP address of the account with that legacy DN (`None`: nothing to rewrite).
async fn resolve_ex_mailboxes(ctx: &Ctx, op: &Node) -> Option<Node> {
    fn is_ex(m: &Node) -> bool {
        m.name == "Mailbox" && m.t_text("RoutingType").is_some_and(|r| r.trim().eq_ignore_ascii_case("EX")) && m.t_text("EmailAddress").is_some_and(|a| a.trim_start().starts_with('/'))
    }
    fn any_ex(n: &Node) -> bool {
        is_ex(n) || n.children.iter().any(any_ex)
    }
    fn collect(n: &Node, out: &mut Vec<String>) {
        if is_ex(n) {
            out.push(n.t_text("EmailAddress").unwrap_or_default().trim().to_owned());
        }
        for c in &n.children {
            collect(c, out);
        }
    }
    fn rewrite(n: &mut Node, accounts: &[(String, String)]) {
        if is_ex(n) {
            let dn = n.t_text("EmailAddress").unwrap_or_default().trim().to_owned();
            if let Some((_, smtp)) = accounts.iter().find(|(d, _)| d.eq_ignore_ascii_case(&dn)) {
                for c in &mut n.children {
                    match c.name.as_str() {
                        "EmailAddress" => c.text = smtp.clone(),
                        "RoutingType" => c.text = "SMTP".into(),
                        _ => {}
                    }
                }
            }
            return;
        }
        for c in &mut n.children {
            rewrite(c, accounts);
        }
    }
    if !any_ex(op) {
        return None;
    }
    // The legacyExchangeDN of the address, or an x500 proxy address equal to it (`Snapshot::resolve_legacy_dn`).
    let snap = ctx.snapshot().await.ok()?;
    let mut dns = Vec::new();
    collect(op, &mut dns);
    let accounts: Vec<(String, String)> = dns
        .into_iter()
        .filter_map(|dn| match snap.resolve_legacy_dn(&dn)? {
            ex_directory::Recipient::Mailbox(a) => Some((dn, a.address)),
            ex_directory::Recipient::Group(g) => g.address.map(|a| (dn, a)),
            _ => None,
        })
        .collect();
    let mut n = op.clone();
    rewrite(&mut n, &accounts);
    Some(n)
}

/// One operation's future, on the heap.
type OpFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = R<String>> + Send + 'a>>;

/// Boxes an operation call as an `async` block that only captures the request. Creating the operation's own future inside the
/// block (not in `dispatch_op`) keeps that future's stack slot in the poll frame of the one operation that runs; with every
/// arm's future built in `dispatch_op` itself a debug build reserved the sum of all of them (over 300 KB) per request.
macro_rules! op_future {
    ($call:expr) => {
        Box::pin(async move { $call.await })
    };
}

pub async fn dispatch(ctx: &Ctx, op: &Node) -> R<String> {
    let resolved = if matches!(op.name.as_str(), "CreateItem" | "UpdateItem") { Box::pin(resolve_ex_mailboxes(ctx, op)).await } else { None };
    let op = resolved.as_ref().unwrap_or(op);
    // Each operation runs as its own boxed future (see `op_future!`), so the call chain keeps only that operation's frame.
    dispatch_op(ctx, op).await
}

fn dispatch_op<'a>(ctx: &'a Ctx, op: &'a Node) -> OpFuture<'a> {
    // Live capture: the wire element names of the OOF and availability operations carry a `Request` suffix
    // (`Messages.xsd`: GetUserAvailabilityRequest, GetUserOofSettingsRequest, SetUserOofSettingsRequest). The unsuffixed
    // names are what OWA's JSON adapter builds.
    match op.name.as_str() {
        "GetUserOofSettingsRequest" => return op_future!(misc::get_oof(ctx, op)),
        "SetUserOofSettingsRequest" => return op_future!(misc::set_oof(ctx, op)),
        "GetUserAvailabilityRequest" => return op_future!(availability::get_user_availability(ctx, op)),
        _ => {}
    }
    match op.name.as_str() {
        "GetFolder" => op_future!(folders::get_folder(ctx, op)),
        "FindFolder" => op_future!(folders::find_folder(ctx, op)),
        "CreateFolder" => op_future!(folders::create_folder(ctx, op)),
        "DeleteFolder" => op_future!(folders::delete_folder(ctx, op)),
        "UpdateFolder" => op_future!(folders::update_folder(ctx, op)),
        "MoveFolder" => op_future!(folders::move_folder(ctx, op)),
        "CopyFolder" => op_future!(folders::copy_folder(ctx, op)),
        "GetReminders" => op_future!(reminders::get_reminders(ctx, op)),
        "PerformReminderAction" => op_future!(reminders::perform_reminder_action(ctx, op)),
        "GetUserRetentionPolicyTags" => op_future!(misc::get_user_retention_policy_tags(ctx, op)),
        "CreateFolderPath" => op_future!(folders::create_folder_path(ctx, op)),
        "FindMeetingTimeCandidates" => op_future!(meeting_times::find_meeting_time_candidates(ctx, op)),
        "GetMailTips" => op_future!(mailtips::get_mail_tips(ctx, op)),
        "GetServiceConfiguration" => op_future!(mailtips::get_service_configuration(ctx, op)),
        "MarkAsJunk" => op_future!(junk::mark_as_junk(ctx, op)),
        "EmptyFolder" => op_future!(folders::empty_folder(ctx, op)),
        "MarkAllItemsAsRead" => op_future!(folders::mark_all_read(ctx, op)),
        "SyncFolderHierarchy" => op_future!(sync::sync_folder_hierarchy(ctx, op)),
        "SyncFolderItems" => op_future!(sync::sync_folder_items(ctx, op)),
        "GetItem" => op_future!(items::get_item(ctx, op)),
        "StartSearchSession" => op_future!(search::start_search_session(ctx, op)),
        "GetSearchSuggestions" => op_future!(search::get_search_suggestions(ctx, op)),
        "ExecuteSearch" => op_future!(search::execute_search(ctx, op)),
        "EndSearchSession" => op_future!(search::end_search_session(ctx, op)),
        "FindItem" => op_future!(query::find_item(ctx, op)),
        "FindConversation" => op_future!(conversation::find_conversation(ctx, op)),
        "ApplyConversationAction" => op_future!(conversation_action::apply_conversation_action(ctx, op)),
        "GetConversationItems" => op_future!(conversation::get_conversation_items(ctx, op)),
        "CreateItem" => op_future!(items::create_item(ctx, op)),
        "UpdateItem" => op_future!(items::update_item(ctx, op)),
        "DeleteItem" => op_future!(items::delete_item(ctx, op)),
        "MoveItem" => op_future!(items::move_or_copy(ctx, op, true)),
        "CopyItem" => op_future!(items::move_or_copy(ctx, op, false)),
        "SendItem" => op_future!(items::send_item(ctx, op)),
        "GetAttachment" => op_future!(attach::get_attachment(ctx, op)),
        "CreateAttachment" => op_future!(attach::create_attachment(ctx, op)),
        "DeleteAttachment" => op_future!(attach::delete_attachment(ctx, op)),
        "Subscribe" => op_future!(notify::subscribe(ctx, op)),
        "Unsubscribe" => op_future!(notify::unsubscribe(ctx, op)),
        "GetEvents" => op_future!(notify::get_events(ctx, op)),
        "ResolveNames" => op_future!(directory::resolve_names(ctx, op)),
        "ExpandDL" => op_future!(directory::expand_dl(ctx, op)),
        "ConvertId" => op_future!(misc::convert_id(ctx, op)),
        "GetUserOofSettings" => op_future!(misc::get_oof(ctx, op)),
        "SetUserOofSettings" => op_future!(misc::set_oof(ctx, op)),
        "GetUserAvailability" => op_future!(availability::get_user_availability(ctx, op)),
        "GetServerTimeZones" => op_future!(misc::get_server_time_zones(ctx, op)),
        "GetPasswordExpirationDate" => op_future!(misc::get_password_expiration_date(ctx, op)),
        "GetRoomLists" => op_future!(misc::get_room_lists(ctx, op)),
        "GetDelegate" => op_future!(delegate::get_delegate(ctx, op)),
        "GetInboxRules" => op_future!(rules::get_inbox_rules(ctx, op)),
        "UpdateInboxRules" => op_future!(rules::update_inbox_rules(ctx, op)),
        "AddDelegate" => op_future!(delegate::add_delegate(ctx, op)),
        "UpdateDelegate" => op_future!(delegate::update_delegate(ctx, op)),
        "RemoveDelegate" => op_future!(delegate::remove_delegate(ctx, op)),
        "GetRooms" => op_future!(misc::get_rooms(ctx, op)),
        "GetUserConfiguration" => op_future!(userconfig::get_user_configuration(ctx, op)),
        "GetSpecificUserConfiguration" => op_future!(userconfig::get_specific_user_configuration(ctx, op)),
        "CreateUserConfiguration" => op_future!(userconfig::create_user_configuration(ctx, op)),
        "UpdateUserConfiguration" => op_future!(userconfig::update_user_configuration(ctx, op)),
        "DeleteUserConfiguration" => op_future!(userconfig::delete_user_configuration(ctx, op)),
        "FindPeople" => op_future!(people::find_people(ctx, op)),
        "GetPersona" => op_future!(people::get_persona(ctx, op)),
        "GetAppManifests" => op_future!(addins::get_app_manifests(ctx, op)),
        "GetClientExtension" => op_future!(addins::get_client_extension(ctx, op)),
        "SetClientExtension" => op_future!(addins::set_client_extension(ctx, op)),
        "UninstallApp" => op_future!(addins::uninstall_app(ctx, op)),
        "DisableApp" => op_future!(addins::disable_app(ctx, op)),
        "GetAppMarketplaceUrl" => op_future!(addins::get_app_marketplace_url(ctx, op)),
        "InstallApp" => op_future!(addins::install_app(ctx, op)),
        "GetClientAccessToken" => op_future!(addins::get_client_access_token(ctx, op)),
        "GetPrivateCatalogAddIns" => op_future!(addins::get_private_catalog_addins(ctx, op)),
        "GetLastPrivateCatalogUpdate" => op_future!(addins::get_last_private_catalog_update(ctx, op)),
        "GetSharingMetadata" => op_future!(sharing::get_sharing_metadata(ctx, op)),
        "GetSharingFolder" => op_future!(sharing::get_sharing_folder(ctx, op)),
        "RefreshSharingFolder" => op_future!(sharing::refresh_sharing_folder(ctx, op)),
        "ReportMessage" => op_future!(junk::report_message(ctx, op)),
        "ArchiveItem" => op_future!(junk::archive_item(ctx, op)),
        "ExportItems" => op_future!(transfer::export_items(ctx, op)),
        "UploadItems" => op_future!(transfer::upload_items(ctx, op)),
        name if KNOWN_OPS.split_whitespace().any(|k| k == name) => op_future!(async { Ok(unsupported(name)) }),
        // Live capture: the same fault text as every other malformed request.
        _ => op_future!(async { Err(EwsError::new("ErrorInvalidRequest")) }),
    }
}

/// `ErrorInvalidOperation` in the operation's normal response element (not a fault).
fn unsupported(op: &str) -> String {
    let e = EwsError::msg("ErrorInvalidOperation", format!("The operation {op} is not supported by this server."));
    let mut o = Out::new();
    if matches!(op, "CreateMeetingSpace" | "DeleteMeetingSpace" | "FindMeetingSpaceByJoinUrl" | "GetMeetingSpace" |  "UpdateMeetingSpace") {
        // These operations' responses are a single message element, not a `ResponseMessages` list.
        o.start(&format!("m:{op}ResponseMessage"), &[("xmlns:m", NS_M), ("xmlns:t", NS_T), ("ResponseClass", "Error")]);
        o.el("m:MessageText", &e.message);
        o.el("m:ResponseCode", e.code);
        o.el("m:DescriptiveLinkKey", "0");
        o.end(&format!("m:{op}ResponseMessage"));
        return o.finish();
    }
    open(&mut o, op);
    error_message(&mut o, &format!("{op}ResponseMessage"), &e);
    close(&mut o, op);
    o.finish()
}

pub fn open(o: &mut Out, op: &str) {
    o.start(&format!("m:{op}Response"), &[("xmlns:m", NS_M), ("xmlns:t", NS_T)]);
    o.start("m:ResponseMessages", &[]);
}

pub fn close(o: &mut Out, op: &str) {
    o.end("m:ResponseMessages");
    o.end(&format!("m:{op}Response"));
}

pub fn error_message(o: &mut Out, name: &str, e: &EwsError) {
    error_message_class(o, name, "Error", e);
}

pub fn error_message_class(o: &mut Out, name: &str, class: &str, e: &EwsError) {
    let n = format!("m:{name}");
    o.start(&n, &[("ResponseClass", class)]);
    o.el("m:MessageText", &e.message);
    o.el("m:ResponseCode", e.code);
    o.el("m:DescriptiveLinkKey", "0");
    if let Some(x) = &e.message_xml {
        o.start("m:MessageXml", &[]);
        o.raw(x);
        o.end("m:MessageXml");
    }
    // Message types derived from ItemInfo / AttachmentInfo require their payload element even in errors.
    if matches!(name, "GetItemResponseMessage" | "ArchiveItemResponseMessage" | "CreateItemResponseMessage" | "UpdateItemResponseMessage" | "MoveItemResponseMessage" | "CopyItemResponseMessage") {
        o.empty("m:Items", &[]);
    } else if matches!(name, "GetFolderResponseMessage" | "CreateFolderResponseMessage" | "UpdateFolderResponseMessage" | "MoveFolderResponseMessage" | "CopyFolderResponseMessage") {
        // Lab: FolderInfoResponseMessage keeps its (empty) `Folders` element in an error.
        o.empty("m:Folders", &[]);
    } else if name == "SyncFolderItemsResponseMessage" {
        // Lab: the sync messages keep their (empty) SyncState and "last in range" in an error.
        o.empty("m:SyncState", &[]);
        o.bool_el("m:IncludesLastItemInRange", true);
    } else if name == "SyncFolderHierarchyResponseMessage" {
        o.empty("m:SyncState", &[]);
        o.bool_el("m:IncludesLastFolderInRange", true);
    } else if matches!(name, "GetAttachmentResponseMessage" | "CreateAttachmentResponseMessage") {
        o.empty("m:Attachments", &[]);
    }
    o.end(&n);
}

/// One response message: success (with `content` after the ResponseCode) or the error.
pub fn message(o: &mut Out, name: &str, r: R<String>) {
    match r {
        Ok(content) => {
            let n = format!("m:{name}");
            o.start(&n, &[("ResponseClass", "Success")]);
            o.el("m:ResponseCode", "NoError");
            o.raw(&content);
            o.end(&n);
        }
        Err(e) => error_message(o, name, &e),
    }
}

/// Children of `container` that are in the types namespace.
pub fn typed_children(container: Option<&Node>) -> Vec<&Node> {
    container.map(|c| c.children.iter().filter(|n| n.ns == NS_T).collect()).unwrap_or_default()
}

pub fn require<'a>(n: Option<&'a Node>, what: &str) -> R<&'a Node> {
    n.ok_or_else(|| EwsError::msg("ErrorSchemaValidation", format!("The request failed schema validation: the element {what} is missing.")))
}
