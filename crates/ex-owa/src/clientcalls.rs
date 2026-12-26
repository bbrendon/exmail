//! The calls the OWA client makes while it starts, as the lab answers them (recorded with reatest1, `analysis/90-owa.md`):
//! the liveness ping, the notification channel, page-load telemetry, the persona photo and the small JSON actions
//! (`OWAService`: GetOtherMailboxConfiguration, ValidateAggregatedConfiguration, GetUserVoiceData, GetUnseenLightningIds,
//! GetDaysUntilPasswordExpiration, SubscribeToNotification, GetMailboxJunkEmailConfiguration, GetMailboxMessageConfiguration).

use crate::{Req, actions::Answer};
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use ex_store::{Account, VdirSide};
use serde_json::{Value, json};

/// The 1x1 transparent GIF of the lab for a persona without a photo.
pub(crate) const NO_PHOTO: [u8; 42] = [
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 1, 0, 1, 0, 0x80, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0x21, 0xf9, 4, 1, 0, 0, 1, 0, 0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 1, 0x4c, 0,
    0x3b,
];
/// The 1x1 GIF `plt1.ashx` answers with.
const PLT_GIF: [u8; 43] = [
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 1, 0, 1, 0, 0xf0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0x21, 0xf9, 4, 1, 0, 0, 1, 0, 0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x4c, 1, 0,
    0x3b,
];

fn base(status: StatusCode, content_type: &'static str, cache: &'static str, body: Vec<u8>) -> Response {
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    let h = resp.headers_mut();
    if !content_type.is_empty() {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if cache.contains("no-store") {
        h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    }
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

/// `GET ping.owa`: the keep-alive, answered with the status 242 and no body.
pub fn ping() -> Response {
    base(StatusCode::from_u16(242).unwrap_or(StatusCode::OK), "", "no-cache, no-store", Vec::new())
}

/// `POST plt1.ashx`: the page-load timings of the client; a 1x1 GIF comes back.
pub fn page_load_telemetry() -> Response {
    base(StatusCode::OK, "image/gif", "private", PLT_GIF.to_vec())
}

fn header_block() -> Value {
    json!({"ServerVersionInfo": {"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": "V2017_08_18"}})
}

fn options_answer(options: Value) -> Value {
    json!({"Header": header_block(), "ErrorCode": 0, "ErrorMessage": null, "IsUserError": false, "UserPrompt": null, "WasSuccessful": true, "Options": options})
}

/// `GetMailboxMessageConfiguration` (`MessageConfiguration`): the mail options of the mailbox. The values of a fresh mailbox are
/// the lab's; what `OWA.UserOptions` of the user already holds takes their place.
pub fn message_defaults() -> Value {
    json!({
        "AfterMoveOrDeleteBehavior": 1, "AlwaysShowBcc": false, "AlwaysShowFrom": false, "AutoAddSignature": false,
        "AutoAddSignatureOnMobile": true, "AutoAddSignatureOnReply": false, "CheckForForgottenAttachments": true,
        "ConversationSortOrder": 5, "DefaultFontColor": "#000000", "DefaultFontFlags": 0, "DefaultFontName": "Calibri",
        "DefaultFontSize": 3, "DefaultFormat": 0, "EmailComposeMode": 0, "EmptyDeletedItemsOnLogoff": false,
        "HideDeletedItems": false, "LinkPreviewEnabled": true, "NewItemNotification": 15, "PreferAccessibleContent": false,
        "PreviewMarkAsReadBehavior": 1, "PreviewMarkAsReadDelaytime": 5, "ReadReceiptResponse": 0, "SendAddressDefault": "",
        "ShowConversationAsTree": false, "SignatureHtml": "", "SignatureText": "", "SignatureTextOnMobile": "",
        "UseDefaultSignatureOnMobile": true,
    })
}

/// `GetMailboxMessageConfiguration`: the `OWA.UserOptions` entries of `MailboxMessageConfigurationSchema` over its defaults.
async fn message_configuration(r: &Req, acct: &Account) -> Value {
    options_answer(Value::Object(crate::owa_user_options::message_options(&r.state, acct).await))
}

/// `GetAllowedOptions`: the option pages the user's role assignments allow; the lab's list (a user with the default roles).
const ALLOWED_OPTIONS: &[&str] = &[
    "AccessibilityPreferences",
    "AccountSettings",
    "AgendaPane",
    "AttachmentOptions",
    "AttachmentPreferences",
    "AttachmentConnectedAccounts",
    "AutomaticReplies",
    "BirthdayCalendar",
    "BlockSenders",
    "CalendarAppearance",
    "CalendarNotifications",
    "CalendarProcessing",
    "CalendarReminders",
    "Clutter",
    "ContactSync",
    "Conversations",
    "DeliveryReports",
    "DistributionGroups",
    "EditInboxRule",
    "FocusedInbox",
    "GeneralNotifications",
    "InboxRules",
    "InboxRules.PeoplePickerRole",
    "JunkReporting",
    "KeyboardShortcuts",
    "LinkPreview",
    "MailboxCleanup",
    "MailboxFolders.GetListRole",
    "MailDisplayOptions",
    "MailQuickActions",
    "MailSignatures",
    "MailUndoOptions",
    "ManageApps",
    "ManageApps.AddFromURL",
    "ManageApps.AddFromFile",
    "ManageApps.Disable",
    "ManageApps.Enable",
    "ManageApps.InstallReadWriteMailboxApps",
    "ManageApps.OfficeStoreAvailable",
    "ManageApps.Remove",
    "ManageDistributionGroups",
    "MarkAsRead",
    "MessageFormat",
    "MessageList",
    "MessageOptions",
    "MobileDevice",
    "MyAccount",
    "OfflineFolders",
    "OfflineSettings",
    "RecentActivity",
    "OwaVersion",
    "Passcode",
    "Password",
    "PopAndImap",
    "ReadingPane",
    "ReadReceipts",
    "Regional",
    "ReplySettings",
    "Smime",
    "TextMessaging",
    "Theme",
];

fn server_version_info() -> Value {
    json!({"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": "V2017_07_11"})
}

/// `GetExtensibilityContext.InternalExecute`: the URLs the add-in host needs (the EWS URL of the front end, the REST URL on
/// the same host, the consent page of the default extension table) and the extension list. The marketplace needs the
/// `Org Marketplace Apps` role and the Office store, neither exists here: `MarketplaceUrl` is the empty string
/// (`text ?? string.Empty`). `Extensions` are the installed add-ins (`crate::extensibility`: the user's extension table and the
/// default extensions of the client's `ext/def` folder).
async fn extensibility_context(r: &Req, acct: &Account, req: &Value) -> Answer {
    let host = &r.state.config.hostname;
    let urls = r.state.store.vdir_urls().await.unwrap_or_default();
    let Some((ews, ews_host)) = [VdirSide::External, VdirSide::Internal]
        .into_iter()
        .find_map(|side| Some((urls.url("ews", side, host)?, urls.host("ews", side, host)?)))
    else {
        return Answer::Fault("ServerNotFoundException", "Unable to find proper HTTP service.");
    };
    let mailbox = format!("{}%40{}", ex_core::ids::mailbox_guid(&acct.primary_address), acct.primary_address.rsplit_once('@').map_or("", |(_, d)| d));
    Answer::Json(json!({
        "ConnectorsEnabled": false, "ConnectorsManagementUrl": null,
        "ConsentUrl": format!("https://{host}/owa/{mailbox}/prem/{}/ext/def/54a84acc-6fd9-4a5f-a5f7-883947d4120f/default.html", crate::boot::OWA_VERSION),
        "CustomExtensionsEnabled": false, "EwsUrl": ews, "Extensions": crate::extensibility::extensions(r, acct, req).await,
        "IsInOrgMarketplaceRole": false, "MarketplaceUrl": "", "RestUrl": format!("https://{ews_host}/api")
    }))
}

/// Dispatches the actions of this module. `None` when the action is not one of them.
pub async fn run(r: &Req, acct: &Account, action: &str, req: &Value) -> Option<Answer> {
    let ok = |v: Value| Some(Answer::Json(v));
    match action {
        "GetAllowedOptions" => ok(json!({"Header": {"ServerVersionInfo": server_version_info()}, "AllowedOptions": ALLOWED_OPTIONS})),
        "GetCalendarView" => Some(Box::pin(crate::calendar::calendar_view(r, acct, req)).await),
        "GetCalendarFolders" => ok(crate::calendar::calendar_folders(r, acct).await),
        "GetCalendarFolderConfiguration" => Some(Box::pin(crate::calactions::get_calendar_folder_configuration(r, acct, req)).await),
        "GetCalendarSharingRecipientInfo" => Some(Box::pin(crate::calactions::get_calendar_sharing_recipient_info(r, acct, req)).await),
        "GetCalendarSharingPermissions" => Some(Box::pin(crate::calactions::get_calendar_sharing_permissions(r, acct, req)).await),
        "SetCalendarSharingPermissions" => Some(Box::pin(crate::calshare_write::set_permissions(r, acct, req)).await),
        "UpdateCalendarSharingPermissions" => Some(Box::pin(crate::calshare_write::update_permissions(r, acct, req)).await),
        "DeleteCalendarSharingPermissions" => Some(Box::pin(crate::calshare_write::delete_permissions(r, acct, req)).await),
        "SendCalendarSharingInvite" => Some(Box::pin(crate::calshare_write::send_calendar_sharing_invite(r, acct, req)).await),
        "AddSharedCalendar" => Some(Box::pin(crate::calshare_write::add_shared_calendar(r, acct, req)).await),
        "SetCalendarPublishing" => Some(Box::pin(crate::calshare_write::set_calendar_publishing(r, acct, req)).await),
        "SubscribeInternetCalendar" => Some(Box::pin(crate::calshare_write::subscribe_internet_calendar(r, acct, req)).await),
        "ApplyConversationThreadAction" => Some(Box::pin(crate::mailbulk::apply_conversation_thread_action(r, acct, req)).await),
        "GetThreadedConversationItems" => Some(Box::pin(crate::mailbulk::get_threaded_conversation_items(r, acct, req)).await),
        "GetSharingPermissions" => Some(Box::pin(crate::sharing_entity::get_sharing_permissions(r, acct, req)).await),
        "GetSharingPermissionInfo" => Some(Box::pin(crate::sharing_entity::get_sharing_permission_info(r, acct, req)).await),
        "CreateSharingPermission" => Some(Box::pin(crate::sharing_entity::create_sharing_permission(r, acct, req)).await),
        "GetSharingInfo" => Some(crate::calsharing_ops::get_sharing_info()),
        "GetSharingInformation" => Some(crate::calsharing_ops::get_sharing_information(req)),
        "SubscribeInternalCalendar" => Some(Box::pin(crate::calsharing_ops::subscribe_internal_calendar(r, acct, req)).await),
        "AcceptSharedCalendarInvite" => Some(Box::pin(crate::calsharing_ops::accept_shared_calendar_invite(r, acct, req)).await),
        "UpdateSharingPermissions" => Some(Box::pin(crate::calsharing_ops::update_sharing_permissions(r, acct, req)).await),
        "DeleteSharingPermission" => Some(Box::pin(crate::calsharing_ops::delete_sharing_permission(r, acct, req)).await),
        "UpdateSharingInvitation" => Some(Box::pin(crate::calsharing_ops::update_sharing_invitation(r, acct, req)).await),
        "UpdateDelegateSharingPermission" => Some(Box::pin(crate::calsharing_ops::update_delegate_sharing_permission(r, acct, req)).await),
        "SyncCalendar" => Some(crate::calsync::sync_calendar(r, acct, req).await),
        "ImportCalendarEvent" => Some(crate::calimport::import_calendar_event(r, acct, req).await),
        "DeleteSharingInvitation" => Some(Box::pin(crate::calsharing_ops::delete_sharing_invitation(r, acct, req)).await),
        "GetSharingInvitations" => Some(Box::pin(crate::sharing_entity::get_sharing_invitations(r, acct, req)).await),
        "ApplyBulkItemAction" => Some(Box::pin(crate::bulkactions::apply_bulk_item_action(r, acct, req)).await),
        "ApplyGroupedItemAction" => Some(Box::pin(crate::bulkactions::apply_grouped_item_action(r, acct, req)).await),
        "CreateAttachmentFromUri" => Some(crate::mailbulk::create_attachment_from_uri()),
        "ConvertAttachmentToInline" => Some(Box::pin(crate::mailbulk::convert_attachment_to_inline(r, acct, req)).await),
        "SyncConversation" => Some(Box::pin(crate::convsync::sync_conversation(r, acct, req)).await),
        "SyncPeople" => Some(Box::pin(crate::peoplesync::sync_people(r, acct, req)).await),
        "GetBirthdayCalendarView" => Some(Box::pin(crate::calactions::get_birthday_calendar_view(r, acct, req)).await),
        "EnableBirthdayCalendar" => Some(Box::pin(crate::calactions::enable_birthday_calendar(r, acct)).await),
        "DisableBirthdayCalendar" => Some(Box::pin(crate::calactions::disable_birthday_calendar(r, acct)).await),
        "CreateBirthdayEvent" => Some(Box::pin(crate::calactions::create_birthday_event(r, acct, req)).await),
        "GetOwaUserEmailSignature" => Some(Box::pin(crate::signature::get(r, acct)).await),
        "SetOwaUserEmailSignature" => Some(Box::pin(crate::signature::set(r, acct, req)).await),
        "GetAttachmentTextPreview" => Some(Box::pin(crate::attachpreview::get_text_preview(r, acct, req)).await),
        "GetAttachmentPreviews" => Some(crate::attachpreview::get_previews(req)),
        "GetEncryptionCerts" => Some(Box::pin(crate::smime::get_encryption_certs(r, req)).await),
        "GetCerts" => Some(Box::pin(crate::smime::get_certs(r, req)).await),
        "GetAvailableCultures" => Some(crate::options_regional::get_available_cultures(&r.state)),
        "GetBirthdayEvent" => Some(Box::pin(crate::calactions::get_birthday_event(r, acct, req)).await),
        "RemoveBirthdayEvent" => Some(Box::pin(crate::calactions::remove_birthday_event(r, acct, req)).await),
        "UpdateBirthdayEvent" => Some(Box::pin(crate::calactions::update_birthday_event(r, acct, req)).await),
        "GetHolidayCalendars" => Some(crate::calactions::get_holiday_calendars()),
        "GetCalendarFeeds" => Some(crate::calactions::calendar_feeds_unavailable()),
        "GetCalendarFeedsLanguagesAndRegions" => Some(crate::calactions::calendar_feeds_languages_unavailable()),
        "PerformReminderAction" => Some(Box::pin(crate::calactions::perform_reminder_action(r, acct, req)).await),
        "GetCalendarEvent" => Some(Box::pin(crate::calitem::get_calendar_event(r, acct, req)).await),
        "SetTimeZone" => Some(Box::pin(crate::userprefs::set_time_zone(r, acct, req)).await),
        "SetUserLocale" => Some(Box::pin(crate::userprefs::set_user_locale(r, acct, req)).await),
        "SetTheme" => Some(Box::pin(crate::userprefs::set_theme(r, acct, req)).await),
        "SetNotificationSettings" => Some(Box::pin(crate::userprefs::set_notification_settings(r, acct, req)).await),
        "ForwardCalendarEvent" => Some(Box::pin(crate::calevents::forward_calendar_event(r, acct, req)).await),
        "RefreshCalendarEvent" => Some(Box::pin(crate::calevents::refresh_calendar_event(r, acct, req)).await),
        "SetLayoutSettings" => Some(Box::pin(crate::userprefs::set_layout_settings(r, acct, req)).await),
        "SetFolderMruConfiguration" => Some(Box::pin(crate::userprefs::set_folder_mru(r, acct, req)).await),
        "DeleteCalendarEvent" => Some(Box::pin(crate::calevents::delete_calendar_event(r, acct, req)).await),
        "CancelCalendarEvent" => Some(Box::pin(crate::calevents::cancel_calendar_event(r, acct, req)).await),
        "RespondToMeetingMessage" => Some(Box::pin(crate::calevents::respond_to_meeting_message(r, acct, req)).await),
        "RespondToCalendarEvent" => Some(Box::pin(crate::calevents::respond_to_calendar_event(r, acct, req)).await),
        "UpdateCalendarEvent" => Some(Box::pin(crate::calevents::update_calendar_event(r, acct, req)).await),
        "GetOtherMailboxConfiguration" => ok(crate::userprefs::get_other_mailbox_configuration(&r.state, acct).await),
        "AddSharedFolders" => Some(Box::pin(crate::userprefs::add_shared_folders(r, acct, req)).await),
        "RemoveSharedFolders" => Some(Box::pin(crate::userprefs::remove_shared_folders(r, acct, req)).await),
        "GetRegionalConfiguration" => Some(crate::options_regional::get_regional_configuration(&r.state)),
        // `GetBposShellInfoNavBarData`: only for a BPOS (Office 365) user; everyone else gets null.
        "GetBposShellInfoNavBarData" => ok(Value::Null),
        "ValidateAggregatedConfiguration" => ok(json!({"Error": null, "FaiUpdates": [], "IsValidated": false, "TypeUpdates": []})),
        // `GetUserVoiceData`: no UserVoice service on-premises, an empty answer.
        "GetUserVoiceData" => Some(Answer::Empty),
        // The "lightning" tips of the client (features to point out); the lab's list, the same for every user.
        "GetUnseenLightningIds" => ok(crate::lightning::unseen(&r.state, acct).await),
        "UpdateLightning" => Some(crate::lightning::update_lightning(r, acct, req).await),
        "UpdateGlobalDelegateOptions" => Some(Box::pin(crate::misc_actions::update_global_delegate_options(r, acct, req)).await),
        "GetMessageCategory" => Some(crate::misc_actions::get_message_category(r, acct).await),
        "ReportMessageToSafetyLibrary" => Some(Box::pin(crate::misc_actions::report_message_to_safety_library(r, acct, req)).await),
        "GetSupportOfficeFaqs" => Some(crate::misc_actions::get_support_office_faqs()),
        "GetAttachmentDownloadToken" => Some(crate::misc_actions::get_attachment_download_token()),
        "UploadPhoto" => Some(crate::photo::upload_photo(r, acct, req).await),
        "GetMailboxMessageConfiguration" => ok(message_configuration(r, acct).await),
        // No password policy of a directory: the lab answers -1 (never expires).
        // `GetReminders`: the reminders of the appointments and tasks (reminders.rs).
        "GetReminders" => ok(crate::reminders::get_reminders(&r.state, acct, &req["Body"]).await),
        // `GetConnectSubscription`: no Connect (social) subscriptions; the lab's answer for a user without the permission.
        "GetConnectSubscription" => ok(json!({"Header": {"ServerVersionInfo": server_version_info()}, "ErrorCode": 3, "ErrorMessage": "Insufficient permissions.",
            "IsUserError": false, "UserPrompt": null, "WasSuccessful": false, "ConnectSubscriptionCollection": {"ConnectSubscriptions": null}})),
        // `GetPersonalListsMapping`: which personal distribution lists contain which addresses; exmail answers none.
        "GetPersonalListsMapping" => ok(json!({"PersonListsMapping": []})),
        "GetDaysUntilPasswordExpiration" => ok(json!(-1)),
        // `GetComplianceConfiguration.InternalExecute`: the RMS templates (none: no IRM configured) and the permission-menu
        // message classifications of the organization (none by default); `OmeSettings` 0 = Office 365 Message Encryption off.
        "GetComplianceConfiguration" => ok(json!({"MessageClassifications": [], "OmeSettings": 0, "RmsTemplates": []})),
        // `GetMessageClassificationCommand.PopulateResponseData`: the `Get-MessageClassification` results with
        // `PermissionMenuVisible`, as {DisplayName, Guid}. exmail stores no message classifications (like
        // `GetComplianceConfiguration` above), so the collection is empty.
        "GetMessageClassification" => ok(crate::options::success("V2017_08_18", json!({"MessageClassificationCollection": {"MessageClassifications": []}}))),
        // `ConnectedAccountsNotification(isOWALogon)`: no connected (POP/IMAP aggregated) accounts to tell about.
        "ConnectedAccountsNotification" => ok(json!({"ConnectedAccountsNotificationResult": true})),
        "GetExtensibilityContext" => Some(extensibility_context(r, acct, req).await),
        "SubscribeToNotification" => ok(crate::notifications::subscribe(r, acct, req).await),
        "UnsubscribeToNotification" => ok(crate::notifications::unsubscribe(r, acct, req)),
        _ => match crate::mailactions::run(r, acct, action, req).await {
            Some(a) => Some(a),
            None => crate::options::run(r, acct, action, req).await,
        },
    }
}
