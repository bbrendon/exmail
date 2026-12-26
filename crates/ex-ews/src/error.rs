//! EWS error model: `ResponseCode` values with Exchange's message texts, and the SOAP fault format.

use crate::xml::{NS_E, NS_T, Out};

/// An EWS error: the `ResponseCodeType` name plus the human readable text.
#[derive(Debug, Clone)]
pub struct EwsError {
    pub code: &'static str,
    pub message: String,
    /// Optional `<t:MessageXml>` content (e.g. `<t:Value Name="BackOffMilliseconds">`).
    pub message_xml: Option<String>,
}

pub type R<T> = Result<T, EwsError>;

impl EwsError {
    pub fn new(code: &'static str) -> Self {
        Self { code, message: default_message(code).to_owned(), message_xml: None }
    }
    pub fn msg(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), message_xml: None }
    }
}

impl From<ex_store::Error> for EwsError {
    fn from(e: ex_store::Error) -> Self {
        match e {
            ex_store::Error::NotFound => EwsError::new("ErrorItemNotFound"),
            ex_store::Error::Conflict(n) => EwsError::msg("ErrorFolderExists", format!("A folder with the name '{n}' already exists.")),
            ex_store::Error::Invalid(m) => EwsError::msg("ErrorInvalidOperation", m),
            ex_store::Error::QuotaExceeded(ex_store::QuotaKind::PublicFolderItemSize) => EwsError::new("ErrorMessageSizeExceeded"),
            ex_store::Error::QuotaExceeded(_) => EwsError::new("ErrorQuotaExceeded"),
            // Lab: a delete of an item of a held mailbox that is in Purges already.
            ex_store::Error::Held => EwsError::msg("ErrorCannotDeleteObject", "Object cannot be deleted."),
            ex_store::Error::DumpsterUpdate(reason) => EwsError::msg(
                "ErrorItemSave",
                format!("The item save operation did not succeed., Operation can not access the Recoverable Items folder Recoverable Items; reason: {reason}."),
            ),
            other => {
                tracing::error!(error = %other, "store error in EWS");
                EwsError::new("ErrorInternalServerError")
            }
        }
    }
}

/// The text Exchange uses for a code (only the common ones; others get a generic sentence).
pub fn default_message(code: &str) -> &'static str {
    match code {
        "NoError" => "",
        "ErrorInvalidRetentionTagNone" => "No retention tags were found for this user.",
        "ErrorInvalidRetentionTagInvisible" => "The retention tag is not allowed to be applied.",
        "ErrorInvalidRetentionTagTypeMismatch" => "The retention tag to be applied doesn't match the target archive or policy tag type.",
        "ErrorInvalidRetentionTagInheritance" => "Retention tag can only be applied explicitly.  Please set the IsExplicit attribute to true.",
        "ErrorInvalidRetentionTagIdGuid" => "Retention tag ID should be a non-empty GUID.",
        "ErrorInvalidPropertySet" => "Set action is invalid for property.",
        "ErrorInvalidPropertyDelete" => "The delete action is not supported for this property.",
        "ErrorInvalidPropertyAppend" => "The append action is not supported for this property.",
        "ErrorInvalidPropertyUpdateSentMessage" => "Update operation is invalid for property of a sent message.",
        "ErrorUpdatePropertyMismatch" => "Property for update does not match property in object.",
        "ErrorIncorrectUpdatePropertyCount" => "An object within a change description must contain one and only one property to modify.",
        "ErrorItemNotFound" => "The specified object was not found in the store., The process failed to get the correct properties.",
        "ErrorCalendarOccurrenceIndexIsOutOfRecurrenceRange" => "Occurrence index is out of recurrence range.",
        "ErrorCalendarOccurrenceIsDeletedFromRecurrence" => "Occurrence with this index was previously deleted from the recurrence.",
        "ErrorFolderNotFound" => "The specified folder could not be found in the store.",
        "ErrorInvalidId" => "The Id is invalid.",
        "ErrorInvalidIdEmpty" => "Id must be non-empty.",
        "ErrorCannotUseFolderIdForItemId" => "Expected an item Id but received a folder Id.",
        "ErrorInvalidIdMalformed" => "Id is malformed.",
        "ErrorInvalidIdStoreObjectIdTooLong" => "Id exceeded allowable length.",
        "ErrorInvalidChangeKey" => "The change key is invalid.",
        "ErrorChangeKeyRequiredForWriteOperations" => "ChangeKey is required for this operation.",
        "ErrorIrresolvableConflict" => "The send or update operation could not be performed because the change key passed in the request does not match the current change key for the item.",
        "ErrorAccessDenied" => "Access is denied. Check credentials and try again.",
        "ErrorFolderExists" => "A folder with the specified name already exists.",
        "ErrorParentFolderNotFound" => "The specified parent folder could not be found.",
        "ErrorNoFolderClassOverride" => "You cannot specify the FolderClass when creating a non-generic folder.",
        "ErrorDeleteDistinguishedFolder" => "Distinguished folders cannot be deleted.",
        "ErrorCannotDeleteObject" => "Object cannot be deleted.",
        "ErrorInvalidOperation" => "The operation is not valid.",
        "ErrorInvalidRequest" => "The request is invalid.",
        "ErrorTokenSerializationDenied" => "The requesting account does not have permission to serialize tokens.",
        "ErrorInvalidSyncStateData" => "Synchronization state data is corrupt or otherwise invalid.",
        "ErrorSyncFolderNotFound" => "The folder to be synchronized could not be found.",
        "ErrorInvalidSubscription" => "Subscription is invalid.",
        "ErrorSubscriptionNotFound" => "The specified subscription was not found.",
        "ErrorInvalidWatermark" => "The watermark is invalid.",
        "ErrorNameResolutionNoResults" => "No results were found.",
        "ErrorNameResolutionMultipleResults" => "Multiple results were found.",
        "ErrorMissingItemForCreateItemAttachment" => "An item must be specified when creating an item attachment.",
        "ErrorInvalidAttachmentId" => "The specified attachment Id is invalid.",
        "ErrorInvalidServerVersion" => "The specified server version is invalid.",
        "ErrorDuplicateSOAPHeader" => "A duplicate SOAP header was received.",
        "ErrorSchemaValidation" => "The request failed schema validation.",
        "ErrorInternalServerError" => "An internal server error occurred. The operation failed.",
        "ErrorNoPublicFolderReplicaAvailable" => "There are no public folder servers available.",
        "ErrorQuotaExceeded" => "Mailbox has exceeded maximum mailbox size.",
        "ErrorMessageSizeExceeded" => "The message exceeds the maximum supported size.",
        "ErrorSendAsDenied" => "The user account which was used to submit this request does not have the right to send mail on behalf of the specified sending account.",
        "ErrorMimeContentInvalid" => "Invalid MIME content.",
        "ErrorMimeContentConversionFailed" => "MIME content conversion failed.",
        "ErrorMissingRecipients" => "A message needs to have at least one recipient.",
        "ErrorInvalidRecipients" => "At least one recipient isn't valid.",
        "ErrorMailRecipientNotFound" => "Mail recipient is not found.",
        "ErrorExceededFindCountLimit" => "You have exceeded the maximum number of objects that can be returned for the find operation. Use paging to reduce the result size and try your request again.",
        "ErrorExceededSubscriptionCount" => "You have exceeded the available subscriptions for your account.  Remove unnecessary subscriptions and try your request again.",
        "ErrorInvalidFolderId" => "Folder Id is invalid.",
        "ErrorItemSave" => "The item save operation did not succeed.",
        "ErrorMoveCopyFailed" => "The move or copy operation failed.",
        "ErrorNotImplemented" => "The requested operation is not implemented.",
        "ErrorImpersonateUserDenied" => "The account does not have permission to impersonate the requested user.",
        "ErrorInvalidPropertyRequest" => "Property is not valid for this object type.",
        "ErrorInvalidExtendedProperty" => "The extended property attribute combination is invalid.",
        "ErrorInvalidExtendedPropertyValue" => "The extended property value is inconsistent with its type.",
        "ErrorUnsupportedMapiPropertyType" => "The MAPI property type is not supported.",
        "ErrorNoPropertyTagForCustomProperties" => "Custom properties cannot be specified using property tags.  The GUID and Id/Name combination must be used instead.",
        "ErrorUnsupportedPropertyDefinition" => "PropertyDefinition is not supported in searches.",
        "ErrorInvalidPagingMaxRows" => "MaxEntriesReturned must be greater than zero.",
        "ErrorInvalidFractionalPagingParameters" => "Invalid fractional paging offset values.",
        "ErrorInvalidSubscriptionRequest" => "A subscription can only be established on a single public folder or on folders from a single mailbox.",
        "ErrorNoFreeBusyAccess" => "The free/busy information cannot be retrieved.",
        "ErrorInvalidExchangeImpersonationHeaderData" => "An ExchangeImpersonation SOAP header must contain a user principal name, user SID, or primary SMTP address.",
        "ErrorNonPrimarySmtpAddress" => "The primary SMTP address must be specified when referencing a mailbox.",
        "ErrorInvalidUserPrincipalName" => "The impersonation principal name is invalid.",
        "ErrorImpersonationFailed" => "Impersonation failed.",
        "ErrorItemCorrupt" => "The item is corrupt.",
        "ErrorFolderCorrupt" => "The folder is corrupt.",
        "ErrorRequestStreamTooBig" => "The request stream is too big.",
        "ErrorInvalidIdMonikerTooLong" => "Moniker exceeded allowable length.",
        "ErrorNonExistentMailbox" => "Mailbox does not exist.",
        "ErrorResolveNamesInvalidFolderType" => "Cannot perform ResolveNames for non-contact folder.",
        "ErrorResolveNamesOnlyOneContactsFolderAllowed" => "Only one contacts folder can be specified in request.",
        "ErrorInvalidNameForNameResolution" => "The specified value is not a valid name for name resolution.",
        "ErrorInvalidItemForOperationExpandDL" => "ExpandDL operation does not support this item type.",
        "ErrorNotDelegate" => "The user is not a delegate for the mailbox.",
        "ErrorDelegateNoUser" => "The delegate does not map to a user in the Active Directory.",
        "ErrorDelegateAlreadyExists" => "The user is already a delegate for the mailbox.",
        "ErrorDelegateCannotAddOwner" => "This is an invalid operation. Cannot add owner as delegate.",
        "ErrorDelegateValidationFailed" => "Cannot add the delegate user. Failed to validate the changes.",
        "ErrorInvalidDelegatePermission" => "Invalid Delegate Folder Permission.",
        "ErrorInvalidUserSid" => "The user SID is invalid or does not map to a user in the Active Directory.",
        "ErrorMissingUserIdInformation" => "Missing information for delegate user. You must either specify a valid SMTP address or SID.",
        "ErrorDistinguishedUserNotSupported" => "DistinguishedUser should not be specified for a Delegate User.",
        "ErrorMissingInformationEmailAddress" => "EmailAddress or ItemId must be included in the request.",
        "ErrorNameResolutionNoMailbox" => "User must have a mailbox for name resolution operations.",
        "ErrorServerBusy" => "The server cannot service this request right now. Try again later.",
        _ => "An error occurred while processing the request.",
    }
}

/// The SOAP fault body (HTTP 500) for request-level failures, in Exchange's shape.
pub fn fault_body(e: &EwsError) -> String {
    let mut o = Out::new();
    o.start("s:Fault", &[]);
    o.start("faultcode", &[("xmlns:a", NS_T)]);
    o.text(&format!("a:{}", e.code));
    o.end("faultcode");
    o.el_attrs("faultstring", &[("xml:lang", "en-US")], &e.message);
    o.start("detail", &[]);
    o.el_attrs("e:ResponseCode", &[("xmlns:e", NS_E)], e.code);
    o.el_attrs("e:Message", &[("xmlns:e", NS_E)], &e.message);
    if let Some(x) = &e.message_xml {
        o.start("t:MessageXml", &[("xmlns:t", NS_T)]);
        o.raw(x);
        o.end("t:MessageXml");
    }
    o.end("detail");
    o.end("s:Fault");
    o.finish()
}
