//! Sharing operations: `GetSharingMetadata`, `GetSharingFolder`, `RefreshSharingFolder` and the `AcceptSharingInvitation`
//! response object of `CreateItem`.
//!
//!
//! What the service does for sharing between mailboxes of one organization (provider `ms-exchange-internal`): the sharer's
//! side is the folder permission (`SharingProviderHandlerInternal.InternalPerformInvitation`: `FolderPermissionContext.
//! AddOrChangePermission` of the recipient on the folder, Editor / Reviewer, `FreeBusy` for a calendar), done by the
//! sender of the invitation (`SharingMessageItem.OnBeforeSend`, which the EWS `CreateItem` of a message does not run: the
//! service sets no permissions when a `SharingMessage` is created through EWS; Outlook sets the folder permissions through
//! MAPI, Outlook on the web through its own service actions). The recipient's side is `Subscribe`: for an internal
//! sharing message `InternalPerformSubscribe` only returns `SubscribeResultsInternal` (data type, initiator, folder id,
//! mailbox id): no folder or subscription is created in the recipient's mailbox, the client adds the shared folder
//! itself. `GetSharingMetadata`, `GetSharingFolder` (a subscription lookup) and `RefreshSharingFolder` belong to the
//! external (federated) sharing, which needs a federation trust: exmail has none and no sharing subscriptions.

use super::misc::single;
use crate::{
    Ctx, access,
    error::{EwsError, R},
    mime,
    render::{resolve_folder, resolve_item_id},
    xml::{self, Node, Out},
};

/// `SmtpAddress.IsValidSmtpAddress` for the addresses of the sharing requests.
fn valid_smtp(a: &str) -> bool {
    !a.is_empty() && a.split_once('@').is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !d.contains('@') && d.contains('.') && !a.chars().any(|c| c.is_whitespace() || c.is_control()))
}

fn invalid_smtp() -> EwsError {
    // `Util.ValidateSmtpAddress`: ErrorInvalidSmtpAddressException.
    EwsError::msg("ErrorInvalidSmtpAddress", "The SMTP address format is invalid.")
}

/// `SharingDataType.FromContainerClass(...).IsExternallySharable`: Calendar and Contacts.
fn externally_sharable(container_class: &str) -> bool {
    let c = container_class.to_ascii_lowercase();
    let is = |p: &str| c == p || c.starts_with(&format!("{p}."));
    is("ipf.appointment") || is("ipf.contact")
}

/// `GetSharingMetadata` (`Services.Core.GetSharingMetadata.Execute`).
pub async fn get_sharing_metadata(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let sender = req.m("SenderSmtpAddress").map(|n| n.trimmed()).unwrap_or_default();
        if !valid_smtp(sender) {
            return Err(invalid_smtp());
        }
        for rcpt in req.m("Recipients").map(|r| r.children.iter().map(|c| c.trimmed()).collect::<Vec<_>>()).unwrap_or_default() {
            if !valid_smtp(rcpt) {
                return Err(invalid_smtp());
            }
        }
        let id = req.m("IdOfFolderToShare").and_then(|n| n.children.first()).ok_or_else(|| EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element IdOfFolderToShare is missing."))?;
        let (_, folder) = resolve_folder(ctx, id, access::need::VISIBLE).await?;
        if !externally_sharable(&folder.folder_class) {
            return Err(EwsError::msg("ErrorInvalidFolderTypeForOperation", "Sharing metadata is not available for this folder type."));
        }
        // `new SharedFolderDataEncryption(ExternalAuthentication.GetCurrent())`: the organization has no federation trust.
        Err(not_federated())
    }
    .await;
    Ok(single("GetSharingMetadata", r))
}

fn not_federated() -> EwsError {
    // ServiceErrors: OrganizationNotFederatedException -> ErrorOrganizationNotFederated.
    EwsError::msg("ErrorOrganizationNotFederated", "Organization is not federated.")
}

/// `GetSharingFolder` (`Services.Core.GetSharingFolder.Execute`): the folder of an external sharing subscription;
/// exmail keeps none, so a valid request finds no folder and the answer has no `SharingFolderId`.
pub async fn get_sharing_folder(_ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let smtp = req.m("SmtpAddress").map(|n| n.trimmed()).unwrap_or_default();
        if !valid_smtp(smtp) {
            return Err(invalid_smtp());
        }
        let data_type = req.m("DataType").map(|n| n.trimmed()).filter(|s| !s.is_empty());
        let shared = req.m("SharedFolderId").map(|n| n.trimmed()).filter(|s| !s.is_empty());
        // Exactly one of DataType and SharedFolderId.
        if data_type.is_some() == shared.is_some() {
            return Err(EwsError::msg("ErrorInvalidGetSharingFolderRequest", "Either DataType or SharedFolderId must be specified, but not both."));
        }
        Ok(String::new())
    }
    .await;
    Ok(single("GetSharingFolder", r))
}

/// `RefreshSharingFolder` (`Services.Core.RefreshSharingFolder.Execute` -> `ExternalSharingEngine.ValidateFolder`):
/// without a sharing subscription for the folder (`SubscriptionNotFoundException`) the refresh fails.
pub async fn refresh_sharing_folder(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let id = req.m("SharingFolderId").and_then(|n| n.children.first()).ok_or_else(|| EwsError::msg("ErrorMissingInformationSharingFolderId", "SharingFolderId must be included in the request."))?;
        let _ = resolve_folder(ctx, id, access::need::VISIBLE).await?;
        // `ExternalSharingEngine.GetLocalFolder`: the subscription is looked up first, then the federation.
        Err(EwsError::msg("ErrorSubscriptionNotFound", "The specified subscription was not found."))
    }
    .await;
    Ok(single("RefreshSharingFolder", r))
}

const METADATA_ATTACHMENT: &str = "sharing_metadata.xml";
const NS_SHARING: &str = "http://schemas.microsoft.com/sharing/2008";

/// `CreateItem` response object `AcceptSharingInvitation` (`PerformAcceptSharingInvitation`): `SharingMessageItem.Subscribe`
/// of the referenced sharing message. The answer is one empty item (`new ItemType[1]`).
pub async fn accept_sharing_invitation(ctx: &Ctx, n: &Node) -> R<String> {
    let reference = n.t("ReferenceItemId").ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
    let (tctx, item, _) = resolve_item_id(ctx, reference.attr("Id").unwrap_or_default(), reference.attr("ChangeKey"), access::need::READ).await?;
    // `SharingMessageItem.Bind`: only a sharing message (class IPM.Sharing...) can be subscribed to.
    let class = item.item_class.to_ascii_lowercase();
    if !(class == "ipm.sharing" || class.starts_with("ipm.sharing.")) || item.blob.is_none() {
        return Err(EwsError::msg("ErrorInvalidReferenceItem", "The reference item does not support the requested operation."));
    }
    let raw = tctx.store().item_content(&item).await.map_err(|_| EwsError::new("ErrorItemCorrupt"))?;
    let doc = mime::parse_doc(&raw, true);
    // `SharingContext.DeserializeFromMessage`: the `sharing_metadata.xml` attachment.
    let Some(att) = doc.attachments.iter().find(|a| a.name.eq_ignore_ascii_case(METADATA_ATTACHMENT)) else {
        return Err(EwsError::msg("ErrorNotSupportedSharingMessage", "The sharing message is not supported."));
    };
    let root = xml::parse(&att.data).map_err(|_| EwsError::msg("ErrorInvalidSharingMessage", "The sharing message is not valid."))?;
    // `SharingMessage.Validate`: DataType, Initiator and one action.
    let action = ["Invitation", "Request", "AcceptOfRequest", "DenyOfRequest"].into_iter().find_map(|a| root.child(NS_SHARING, a));
    let valid = root.name == "SharingMessage" && root.child(NS_SHARING, "DataType").is_some_and(|d| !d.trimmed().is_empty()) && root.child(NS_SHARING, "Initiator").is_some() && action.is_some();
    if !valid {
        return Err(EwsError::msg("ErrorInvalidSharingMessage", "The sharing message is not valid."));
    }
    let providers: Vec<&str> = action.into_iter().flat_map(|a| a.children.iter()).filter(|c| c.name == "Providers").flat_map(|p| p.children.iter()).filter(|p| p.name == "Provider").filter_map(|p| p.attr("Type")).collect();
    match providers.as_slice() {
        // `SharingProviderHandlerInternal.InternalPerformSubscribe`: nothing is created in the mailbox.
        p if p.contains(&"ms-exchange-internal") => {}
        // `SharingProviderHandlerExternal`: the subscription is made against the sharer's organization with a federated token.
        p if p.contains(&"ms-exchange-external") => return Err(not_federated()),
        _ => return Err(EwsError::msg("ErrorNotSupportedSharingMessage", "The sharing message is not supported.")),
    }
    let mut o = Out::new();
    o.empty("m:Items", &[]);
    Ok(o.finish())
}
