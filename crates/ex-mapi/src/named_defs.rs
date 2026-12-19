//! Named properties of MS-OXPROPS (generated: every PidLid* and PidName* property with its property set, LID or
//! name, and data type). Use with [`crate::named::NamedMap`] to get the per-mailbox property id.

use crate::named::NamedDef;
use crate::props::pt;

/// Property set GUIDs.
pub mod set {
    use uuid::Uuid;
    pub const PSETID_ADDRESS: Uuid = Uuid::from_u128(0x0006200400000000c000000000000046);
    pub const PSETID_APPOINTMENT: Uuid = Uuid::from_u128(0x0006200200000000c000000000000046);
    pub const PSETID_ATTACHMENT: Uuid = Uuid::from_u128(0x96357f7f59e147d099a746515c183b54);
    pub const PSETID_CALENDARASSISTANT: Uuid = Uuid::from_u128(0x11000e07b51b40d6af21caa85edab1d0);
    pub const PSETID_COMMON: Uuid = Uuid::from_u128(0x0006200800000000c000000000000046);
    pub const PSETID_LOG: Uuid = Uuid::from_u128(0x0006200a00000000c000000000000046);
    pub const PSETID_MEETING: Uuid = Uuid::from_u128(0x6ed8da90450b101b98da00aa003f1305);
    pub const PSETID_NOTE: Uuid = Uuid::from_u128(0x0006200e00000000c000000000000046);
    pub const PSETID_POSTRSS: Uuid = Uuid::from_u128(0x0006204100000000c000000000000046);
    pub const PSETID_SHARING: Uuid = Uuid::from_u128(0x0006204000000000c000000000000046);
    pub const PSETID_TASK: Uuid = Uuid::from_u128(0x0006200300000000c000000000000046);
    pub const PSETID_UNIFIEDMESSAGING: Uuid = Uuid::from_u128(0x4442858ea9e34e80b900317a210cc15b);
    pub const PSETID_XMLEXTRACTEDENTITIES: Uuid = Uuid::from_u128(0x23239608685d47329c554c95cb4e8e33);
    pub const PSTID_SHARING: Uuid = Uuid::from_u128(0x0006204000000000c000000000000046);
    pub const PS_INTERNET_HEADERS: Uuid = Uuid::from_u128(0x0002038600000000c000000000000046);
    pub const PS_PUBLIC_STRINGS: Uuid = Uuid::from_u128(0x0002032900000000c000000000000046);
}

pub const LID_ADDRESS_BOOK_PROVIDER_ARRAY_TYPE: NamedDef = NamedDef::lid("PidLidAddressBookProviderArrayType", set::PSETID_ADDRESS, 0x8029, pt::LONG);
pub const LID_ADDRESS_BOOK_PROVIDER_EMAIL_LIST: NamedDef = NamedDef::lid("PidLidAddressBookProviderEmailList", set::PSETID_ADDRESS, 0x8028, pt::LONG | pt::MV);
pub const LID_ADDRESS_COUNTRY_CODE: NamedDef = NamedDef::lid("PidLidAddressCountryCode", set::PSETID_ADDRESS, 0x80DD, pt::UNICODE);
pub const LID_AGING_DONT_AGE_ME: NamedDef = NamedDef::lid("PidLidAgingDontAgeMe", set::PSETID_COMMON, 0x850E, pt::BOOLEAN);
pub const LID_ALL_ATTENDEES_STRING: NamedDef = NamedDef::lid("PidLidAllAttendeesString", set::PSETID_APPOINTMENT, 0x8238, pt::UNICODE);
pub const LID_ALLOW_EXTERNAL_CHECK: NamedDef = NamedDef::lid("PidLidAllowExternalCheck", set::PSETID_APPOINTMENT, 0x8246, pt::BOOLEAN);
pub const LID_ANNIVERSARY_EVENT_ENTRY_ID: NamedDef = NamedDef::lid("PidLidAnniversaryEventEntryId", set::PSETID_ADDRESS, 0x804E, pt::BINARY);
pub const LID_APPOINTMENT_AUXILIARY_FLAGS: NamedDef = NamedDef::lid("PidLidAppointmentAuxiliaryFlags", set::PSETID_APPOINTMENT, 0x8207, pt::LONG);
pub const LID_APPOINTMENT_COLOR: NamedDef = NamedDef::lid("PidLidAppointmentColor", set::PSETID_APPOINTMENT, 0x8214, pt::LONG);
pub const LID_APPOINTMENT_COUNTER_PROPOSAL: NamedDef = NamedDef::lid("PidLidAppointmentCounterProposal", set::PSETID_APPOINTMENT, 0x8257, pt::BOOLEAN);
pub const LID_APPOINTMENT_DURATION: NamedDef = NamedDef::lid("PidLidAppointmentDuration", set::PSETID_APPOINTMENT, 0x8213, pt::LONG);
pub const LID_APPOINTMENT_END_DATE: NamedDef = NamedDef::lid("PidLidAppointmentEndDate", set::PSETID_APPOINTMENT, 0x8211, pt::SYSTIME);
pub const LID_APPOINTMENT_END_TIME: NamedDef = NamedDef::lid("PidLidAppointmentEndTime", set::PSETID_APPOINTMENT, 0x8210, pt::SYSTIME);
pub const LID_APPOINTMENT_END_WHOLE: NamedDef = NamedDef::lid("PidLidAppointmentEndWhole", set::PSETID_APPOINTMENT, 0x820E, pt::SYSTIME);
pub const LID_APPOINTMENT_LAST_SEQUENCE: NamedDef = NamedDef::lid("PidLidAppointmentLastSequence", set::PSETID_APPOINTMENT, 0x8203, pt::LONG);
pub const LID_APPOINTMENT_MESSAGE_CLASS: NamedDef = NamedDef::lid("PidLidAppointmentMessageClass", set::PSETID_MEETING, 0x24, pt::UNICODE);
pub const LID_APPOINTMENT_NOT_ALLOW_PROPOSE: NamedDef = NamedDef::lid("PidLidAppointmentNotAllowPropose", set::PSETID_APPOINTMENT, 0x825A, pt::BOOLEAN);
pub const LID_APPOINTMENT_PROPOSAL_NUMBER: NamedDef = NamedDef::lid("PidLidAppointmentProposalNumber", set::PSETID_APPOINTMENT, 0x8259, pt::LONG);
pub const LID_APPOINTMENT_PROPOSED_DURATION: NamedDef = NamedDef::lid("PidLidAppointmentProposedDuration", set::PSETID_APPOINTMENT, 0x8256, pt::LONG);
pub const LID_APPOINTMENT_PROPOSED_END_WHOLE: NamedDef = NamedDef::lid("PidLidAppointmentProposedEndWhole", set::PSETID_APPOINTMENT, 0x8251, pt::SYSTIME);
pub const LID_APPOINTMENT_PROPOSED_START_WHOLE: NamedDef = NamedDef::lid("PidLidAppointmentProposedStartWhole", set::PSETID_APPOINTMENT, 0x8250, pt::SYSTIME);
pub const LID_APPOINTMENT_RECUR: NamedDef = NamedDef::lid("PidLidAppointmentRecur", set::PSETID_APPOINTMENT, 0x8216, pt::BINARY);
pub const LID_APPOINTMENT_REPLY_NAME: NamedDef = NamedDef::lid("PidLidAppointmentReplyName", set::PSETID_APPOINTMENT, 0x8230, pt::UNICODE);
pub const LID_APPOINTMENT_REPLY_TIME: NamedDef = NamedDef::lid("PidLidAppointmentReplyTime", set::PSETID_APPOINTMENT, 0x8220, pt::SYSTIME);
pub const LID_APPOINTMENT_SEQUENCE: NamedDef = NamedDef::lid("PidLidAppointmentSequence", set::PSETID_APPOINTMENT, 0x8201, pt::LONG);
pub const LID_APPOINTMENT_SEQUENCE_TIME: NamedDef = NamedDef::lid("PidLidAppointmentSequenceTime", set::PSETID_APPOINTMENT, 0x8202, pt::SYSTIME);
pub const LID_APPOINTMENT_START_DATE: NamedDef = NamedDef::lid("PidLidAppointmentStartDate", set::PSETID_APPOINTMENT, 0x8212, pt::SYSTIME);
pub const LID_APPOINTMENT_START_TIME: NamedDef = NamedDef::lid("PidLidAppointmentStartTime", set::PSETID_APPOINTMENT, 0x820F, pt::SYSTIME);
pub const LID_APPOINTMENT_START_WHOLE: NamedDef = NamedDef::lid("PidLidAppointmentStartWhole", set::PSETID_APPOINTMENT, 0x820D, pt::SYSTIME);
pub const LID_APPOINTMENT_STATE_FLAGS: NamedDef = NamedDef::lid("PidLidAppointmentStateFlags", set::PSETID_APPOINTMENT, 0x8217, pt::LONG);
pub const LID_APPOINTMENT_SUB_TYPE: NamedDef = NamedDef::lid("PidLidAppointmentSubType", set::PSETID_APPOINTMENT, 0x8215, pt::BOOLEAN);
pub const LID_APPOINTMENT_TIME_ZONE_DEFINITION_END_DISPLAY: NamedDef = NamedDef::lid("PidLidAppointmentTimeZoneDefinitionEndDisplay", set::PSETID_APPOINTMENT, 0x825F, pt::BINARY);
pub const LID_APPOINTMENT_TIME_ZONE_DEFINITION_RECUR: NamedDef = NamedDef::lid("PidLidAppointmentTimeZoneDefinitionRecur", set::PSETID_APPOINTMENT, 0x8260, pt::BINARY);
pub const LID_APPOINTMENT_TIME_ZONE_DEFINITION_START_DISPLAY: NamedDef = NamedDef::lid("PidLidAppointmentTimeZoneDefinitionStartDisplay", set::PSETID_APPOINTMENT, 0x825E, pt::BINARY);
pub const LID_APPOINTMENT_UNSENDABLE_RECIPIENTS: NamedDef = NamedDef::lid("PidLidAppointmentUnsendableRecipients", set::PSETID_APPOINTMENT, 0x825D, pt::BINARY);
pub const LID_APPOINTMENT_UPDATE_TIME: NamedDef = NamedDef::lid("PidLidAppointmentUpdateTime", set::PSETID_APPOINTMENT, 0x8226, pt::SYSTIME);
pub const LID_ATTENDEE_CRITICAL_CHANGE: NamedDef = NamedDef::lid("PidLidAttendeeCriticalChange", set::PSETID_MEETING, 0x1, pt::SYSTIME);
pub const LID_AUTO_FILL_LOCATION: NamedDef = NamedDef::lid("PidLidAutoFillLocation", set::PSETID_APPOINTMENT, 0x823A, pt::BOOLEAN);
pub const LID_AUTO_LOG: NamedDef = NamedDef::lid("PidLidAutoLog", set::PSETID_ADDRESS, 0x8025, pt::BOOLEAN);
pub const LID_AUTO_PROCESS_STATE: NamedDef = NamedDef::lid("PidLidAutoProcessState", set::PSETID_COMMON, 0x851A, pt::LONG);
pub const LID_AUTO_START_CHECK: NamedDef = NamedDef::lid("PidLidAutoStartCheck", set::PSETID_APPOINTMENT, 0x8244, pt::BOOLEAN);
pub const LID_BILLING: NamedDef = NamedDef::lid("PidLidBilling", set::PSETID_COMMON, 0x8535, pt::UNICODE);
pub const LID_BIRTHDAY_EVENT_ENTRY_ID: NamedDef = NamedDef::lid("PidLidBirthdayEventEntryId", set::PSETID_ADDRESS, 0x804D, pt::BINARY);
pub const LID_BIRTHDAY_LOCAL: NamedDef = NamedDef::lid("PidLidBirthdayLocal", set::PSETID_ADDRESS, 0x80DE, pt::SYSTIME);
pub const LID_BUSINESS_CARD_CARD_PICTURE: NamedDef = NamedDef::lid("PidLidBusinessCardCardPicture", set::PSETID_ADDRESS, 0x8041, pt::BINARY);
pub const LID_BUSINESS_CARD_DISPLAY_DEFINITION: NamedDef = NamedDef::lid("PidLidBusinessCardDisplayDefinition", set::PSETID_ADDRESS, 0x8040, pt::BINARY);
pub const LID_BUSY_STATUS: NamedDef = NamedDef::lid("PidLidBusyStatus", set::PSETID_APPOINTMENT, 0x8205, pt::LONG);
pub const LID_CALENDAR_TYPE: NamedDef = NamedDef::lid("PidLidCalendarType", set::PSETID_MEETING, 0x1C, pt::LONG);
pub const LID_CATEGORIES: NamedDef = NamedDef::lid("PidLidCategories", set::PS_PUBLIC_STRINGS, 0x9000, pt::UNICODE | pt::MV);
pub const LID_CC_ATTENDEES_STRING: NamedDef = NamedDef::lid("PidLidCcAttendeesString", set::PSETID_APPOINTMENT, 0x823C, pt::UNICODE);
pub const LID_CHANGE_HIGHLIGHT: NamedDef = NamedDef::lid("PidLidChangeHighlight", set::PSETID_APPOINTMENT, 0x8204, pt::LONG);
pub const LID_CLASSIFICATION: NamedDef = NamedDef::lid("PidLidClassification", set::PSETID_COMMON, 0x85B6, pt::UNICODE);
pub const LID_CLASSIFICATION_DESCRIPTION: NamedDef = NamedDef::lid("PidLidClassificationDescription", set::PSETID_COMMON, 0x85B7, pt::UNICODE);
pub const LID_CLASSIFICATION_GUID: NamedDef = NamedDef::lid("PidLidClassificationGuid", set::PSETID_COMMON, 0x85B8, pt::UNICODE);
pub const LID_CLASSIFICATION_KEEP: NamedDef = NamedDef::lid("PidLidClassificationKeep", set::PSETID_COMMON, 0x85BA, pt::BOOLEAN);
pub const LID_CLASSIFIED: NamedDef = NamedDef::lid("PidLidClassified", set::PSETID_COMMON, 0x85B5, pt::BOOLEAN);
pub const LID_CLEAN_GLOBAL_OBJECT_ID: NamedDef = NamedDef::lid("PidLidCleanGlobalObjectId", set::PSETID_MEETING, 0x23, pt::BINARY);
pub const LID_CLIENT_INTENT: NamedDef = NamedDef::lid("PidLidClientIntent", set::PSETID_CALENDARASSISTANT, 0x15, pt::LONG);
pub const LID_CLIP_END: NamedDef = NamedDef::lid("PidLidClipEnd", set::PSETID_APPOINTMENT, 0x8236, pt::SYSTIME);
pub const LID_CLIP_START: NamedDef = NamedDef::lid("PidLidClipStart", set::PSETID_APPOINTMENT, 0x8235, pt::SYSTIME);
pub const LID_COLLABORATE_DOC: NamedDef = NamedDef::lid("PidLidCollaborateDoc", set::PSETID_APPOINTMENT, 0x8247, pt::UNICODE);
pub const LID_COMMON_END: NamedDef = NamedDef::lid("PidLidCommonEnd", set::PSETID_COMMON, 0x8517, pt::SYSTIME);
pub const LID_COMMON_START: NamedDef = NamedDef::lid("PidLidCommonStart", set::PSETID_COMMON, 0x8516, pt::SYSTIME);
pub const LID_COMPANIES: NamedDef = NamedDef::lid("PidLidCompanies", set::PSETID_COMMON, 0x8539, pt::UNICODE | pt::MV);
pub const LID_CONFERENCING_CHECK: NamedDef = NamedDef::lid("PidLidConferencingCheck", set::PSETID_APPOINTMENT, 0x8240, pt::BOOLEAN);
pub const LID_CONFERENCING_TYPE: NamedDef = NamedDef::lid("PidLidConferencingType", set::PSETID_APPOINTMENT, 0x8241, pt::LONG);
pub const LID_CONTACT_CHARACTER_SET: NamedDef = NamedDef::lid("PidLidContactCharacterSet", set::PSETID_ADDRESS, 0x8023, pt::LONG);
pub const LID_CONTACT_ITEM_DATA: NamedDef = NamedDef::lid("PidLidContactItemData", set::PSETID_ADDRESS, 0x8007, pt::LONG | pt::MV);
pub const LID_CONTACT_LINKED_GLOBAL_ADDRESS_LIST_ENTRY_ID: NamedDef = NamedDef::lid("PidLidContactLinkedGlobalAddressListEntryId", set::PSETID_ADDRESS, 0x80E2, pt::BINARY);
pub const LID_CONTACT_LINK_ENTRY: NamedDef = NamedDef::lid("PidLidContactLinkEntry", set::PSETID_COMMON, 0x8585, pt::BINARY);
pub const LID_CONTACT_LINK_GLOBAL_ADDRESS_LIST_LINK_ID: NamedDef = NamedDef::lid("PidLidContactLinkGlobalAddressListLinkId", set::PSETID_ADDRESS, 0x80E8, pt::CLSID);
pub const LID_CONTACT_LINK_GLOBAL_ADDRESS_LIST_LINK_STATE: NamedDef = NamedDef::lid("PidLidContactLinkGlobalAddressListLinkState", set::PSETID_ADDRESS, 0x80E6, pt::LONG);
pub const LID_CONTACT_LINK_LINK_REJECT_HISTORY: NamedDef = NamedDef::lid("PidLidContactLinkLinkRejectHistory", set::PSETID_ADDRESS, 0x80E5, pt::BINARY | pt::MV);
pub const LID_CONTACT_LINK_NAME: NamedDef = NamedDef::lid("PidLidContactLinkName", set::PSETID_COMMON, 0x8586, pt::UNICODE);
pub const LID_CONTACT_LINK_SEARCH_KEY: NamedDef = NamedDef::lid("PidLidContactLinkSearchKey", set::PSETID_COMMON, 0x8584, pt::BINARY);
pub const LID_CONTACT_LINK_SMTP_ADDRESS_CACHE: NamedDef = NamedDef::lid("PidLidContactLinkSMTPAddressCache", set::PSETID_ADDRESS, 0x80E3, pt::UNICODE | pt::MV);
pub const LID_CONTACTS: NamedDef = NamedDef::lid("PidLidContacts", set::PSETID_COMMON, 0x853A, pt::UNICODE | pt::MV);
pub const LID_CONTACT_USER_FIELD1: NamedDef = NamedDef::lid("PidLidContactUserField1", set::PSETID_ADDRESS, 0x804F, pt::UNICODE);
pub const LID_CONTACT_USER_FIELD2: NamedDef = NamedDef::lid("PidLidContactUserField2", set::PSETID_ADDRESS, 0x8050, pt::UNICODE);
pub const LID_CONTACT_USER_FIELD3: NamedDef = NamedDef::lid("PidLidContactUserField3", set::PSETID_ADDRESS, 0x8051, pt::UNICODE);
pub const LID_CONTACT_USER_FIELD4: NamedDef = NamedDef::lid("PidLidContactUserField4", set::PSETID_ADDRESS, 0x8052, pt::UNICODE);
pub const LID_CONVERSATION_ACTION_LAST_APPLIED_TIME: NamedDef = NamedDef::lid("PidLidConversationActionLastAppliedTime", set::PSETID_COMMON, 0x85CA, pt::SYSTIME);
pub const LID_CONVERSATION_ACTION_MAX_DELIVERY_TIME: NamedDef = NamedDef::lid("PidLidConversationActionMaxDeliveryTime", set::PSETID_COMMON, 0x85C8, pt::SYSTIME);
pub const LID_CONVERSATION_ACTION_MOVE_FOLDER_EID: NamedDef = NamedDef::lid("PidLidConversationActionMoveFolderEid", set::PSETID_COMMON, 0x85C6, pt::BINARY);
pub const LID_CONVERSATION_ACTION_MOVE_STORE_EID: NamedDef = NamedDef::lid("PidLidConversationActionMoveStoreEid", set::PSETID_COMMON, 0x85C7, pt::BINARY);
pub const LID_CONVERSATION_ACTION_VERSION: NamedDef = NamedDef::lid("PidLidConversationActionVersion", set::PSETID_COMMON, 0x85CB, pt::LONG);
pub const LID_CONVERSATION_PROCESSED: NamedDef = NamedDef::lid("PidLidConversationProcessed", set::PSETID_COMMON, 0x85C9, pt::LONG);
pub const LID_CURRENT_VERSION: NamedDef = NamedDef::lid("PidLidCurrentVersion", set::PSETID_COMMON, 0x8552, pt::LONG);
pub const LID_CURRENT_VERSION_NAME: NamedDef = NamedDef::lid("PidLidCurrentVersionName", set::PSETID_COMMON, 0x8554, pt::UNICODE);
pub const LID_DAY_INTERVAL: NamedDef = NamedDef::lid("PidLidDayInterval", set::PSETID_MEETING, 0x11, pt::I2);
pub const LID_DAY_OF_MONTH: NamedDef = NamedDef::lid("PidLidDayOfMonth", set::PSETID_COMMON, 0x1000, pt::LONG);
pub const LID_DELEGATE_MAIL: NamedDef = NamedDef::lid("PidLidDelegateMail", set::PSETID_MEETING, 0x9, pt::BOOLEAN);
pub const LID_DEPARTMENT: NamedDef = NamedDef::lid("PidLidDepartment", set::PSETID_ADDRESS, 0x8010, pt::UNICODE);
pub const LID_DIRECTORY: NamedDef = NamedDef::lid("PidLidDirectory", set::PSETID_APPOINTMENT, 0x8242, pt::UNICODE);
pub const LID_DISTRIBUTION_LIST_CHECKSUM: NamedDef = NamedDef::lid("PidLidDistributionListChecksum", set::PSETID_ADDRESS, 0x804C, pt::LONG);
pub const LID_DISTRIBUTION_LIST_MEMBERS: NamedDef = NamedDef::lid("PidLidDistributionListMembers", set::PSETID_ADDRESS, 0x8055, pt::BINARY | pt::MV);
pub const LID_DISTRIBUTION_LIST_NAME: NamedDef = NamedDef::lid("PidLidDistributionListName", set::PSETID_ADDRESS, 0x8053, pt::UNICODE);
pub const LID_DISTRIBUTION_LIST_ONE_OFF_MEMBERS: NamedDef = NamedDef::lid("PidLidDistributionListOneOffMembers", set::PSETID_ADDRESS, 0x8054, pt::BINARY | pt::MV);
pub const LID_DISTRIBUTION_LIST_STREAM: NamedDef = NamedDef::lid("PidLidDistributionListStream", set::PSETID_ADDRESS, 0x8064, pt::BINARY);
pub const LID_EMAIL1_ADDRESS_TYPE: NamedDef = NamedDef::lid("PidLidEmail1AddressType", set::PSETID_ADDRESS, 0x8082, pt::UNICODE);
pub const LID_EMAIL1_DISPLAY_NAME: NamedDef = NamedDef::lid("PidLidEmail1DisplayName", set::PSETID_ADDRESS, 0x8080, pt::UNICODE);
pub const LID_EMAIL1_EMAIL_ADDRESS: NamedDef = NamedDef::lid("PidLidEmail1EmailAddress", set::PSETID_ADDRESS, 0x8083, pt::UNICODE);
pub const LID_EMAIL1_ORIGINAL_DISPLAY_NAME: NamedDef = NamedDef::lid("PidLidEmail1OriginalDisplayName", set::PSETID_ADDRESS, 0x8084, pt::UNICODE);
pub const LID_EMAIL1_ORIGINAL_ENTRY_ID: NamedDef = NamedDef::lid("PidLidEmail1OriginalEntryId", set::PSETID_ADDRESS, 0x8085, pt::BINARY);
pub const LID_EMAIL2_ADDRESS_TYPE: NamedDef = NamedDef::lid("PidLidEmail2AddressType", set::PSETID_ADDRESS, 0x8092, pt::UNICODE);
pub const LID_EMAIL2_DISPLAY_NAME: NamedDef = NamedDef::lid("PidLidEmail2DisplayName", set::PSETID_ADDRESS, 0x8090, pt::UNICODE);
pub const LID_EMAIL2_EMAIL_ADDRESS: NamedDef = NamedDef::lid("PidLidEmail2EmailAddress", set::PSETID_ADDRESS, 0x8093, pt::UNICODE);
pub const LID_EMAIL2_ORIGINAL_DISPLAY_NAME: NamedDef = NamedDef::lid("PidLidEmail2OriginalDisplayName", set::PSETID_ADDRESS, 0x8094, pt::UNICODE);
pub const LID_EMAIL2_ORIGINAL_ENTRY_ID: NamedDef = NamedDef::lid("PidLidEmail2OriginalEntryId", set::PSETID_ADDRESS, 0x8095, pt::BINARY);
pub const LID_EMAIL3_ADDRESS_TYPE: NamedDef = NamedDef::lid("PidLidEmail3AddressType", set::PSETID_ADDRESS, 0x80A2, pt::UNICODE);
pub const LID_EMAIL3_DISPLAY_NAME: NamedDef = NamedDef::lid("PidLidEmail3DisplayName", set::PSETID_ADDRESS, 0x80A0, pt::UNICODE);
pub const LID_EMAIL3_EMAIL_ADDRESS: NamedDef = NamedDef::lid("PidLidEmail3EmailAddress", set::PSETID_ADDRESS, 0x80A3, pt::UNICODE);
pub const LID_EMAIL3_ORIGINAL_DISPLAY_NAME: NamedDef = NamedDef::lid("PidLidEmail3OriginalDisplayName", set::PSETID_ADDRESS, 0x80A4, pt::UNICODE);
pub const LID_EMAIL3_ORIGINAL_ENTRY_ID: NamedDef = NamedDef::lid("PidLidEmail3OriginalEntryId", set::PSETID_ADDRESS, 0x80A5, pt::BINARY);
pub const LID_END_RECURRENCE_DATE: NamedDef = NamedDef::lid("PidLidEndRecurrenceDate", set::PSETID_MEETING, 0xF, pt::LONG);
pub const LID_END_RECURRENCE_TIME: NamedDef = NamedDef::lid("PidLidEndRecurrenceTime", set::PSETID_MEETING, 0x10, pt::LONG);
pub const LID_EXCEPTION_REPLACE_TIME: NamedDef = NamedDef::lid("PidLidExceptionReplaceTime", set::PSETID_APPOINTMENT, 0x8228, pt::SYSTIME);
pub const LID_FAX1_ADDRESS_TYPE: NamedDef = NamedDef::lid("PidLidFax1AddressType", set::PSETID_ADDRESS, 0x80B2, pt::UNICODE);
pub const LID_FAX1_EMAIL_ADDRESS: NamedDef = NamedDef::lid("PidLidFax1EmailAddress", set::PSETID_ADDRESS, 0x80B3, pt::UNICODE);
pub const LID_FAX1_ORIGINAL_DISPLAY_NAME: NamedDef = NamedDef::lid("PidLidFax1OriginalDisplayName", set::PSETID_ADDRESS, 0x80B4, pt::UNICODE);
pub const LID_FAX1_ORIGINAL_ENTRY_ID: NamedDef = NamedDef::lid("PidLidFax1OriginalEntryId", set::PSETID_ADDRESS, 0x80B5, pt::BINARY);
pub const LID_FAX2_ADDRESS_TYPE: NamedDef = NamedDef::lid("PidLidFax2AddressType", set::PSETID_ADDRESS, 0x80C2, pt::UNICODE);
pub const LID_FAX2_EMAIL_ADDRESS: NamedDef = NamedDef::lid("PidLidFax2EmailAddress", set::PSETID_ADDRESS, 0x80C3, pt::UNICODE);
pub const LID_FAX2_ORIGINAL_DISPLAY_NAME: NamedDef = NamedDef::lid("PidLidFax2OriginalDisplayName", set::PSETID_ADDRESS, 0x80C4, pt::UNICODE);
pub const LID_FAX2_ORIGINAL_ENTRY_ID: NamedDef = NamedDef::lid("PidLidFax2OriginalEntryId", set::PSETID_ADDRESS, 0x80C5, pt::BINARY);
pub const LID_FAX3_ADDRESS_TYPE: NamedDef = NamedDef::lid("PidLidFax3AddressType", set::PSETID_ADDRESS, 0x80D2, pt::UNICODE);
pub const LID_FAX3_EMAIL_ADDRESS: NamedDef = NamedDef::lid("PidLidFax3EmailAddress", set::PSETID_ADDRESS, 0x80D3, pt::UNICODE);
pub const LID_FAX3_ORIGINAL_DISPLAY_NAME: NamedDef = NamedDef::lid("PidLidFax3OriginalDisplayName", set::PSETID_ADDRESS, 0x80D4, pt::UNICODE);
pub const LID_FAX3_ORIGINAL_ENTRY_ID: NamedDef = NamedDef::lid("PidLidFax3OriginalEntryId", set::PSETID_ADDRESS, 0x80D5, pt::BINARY);
pub const LID_F_EXCEPTIONAL_ATTENDEES: NamedDef = NamedDef::lid("PidLidFExceptionalAttendees", set::PSETID_APPOINTMENT, 0x822B, pt::BOOLEAN);
pub const LID_F_EXCEPTIONAL_BODY: NamedDef = NamedDef::lid("PidLidFExceptionalBody", set::PSETID_APPOINTMENT, 0x8206, pt::BOOLEAN);
pub const LID_FILE_UNDER: NamedDef = NamedDef::lid("PidLidFileUnder", set::PSETID_ADDRESS, 0x8005, pt::UNICODE);
pub const LID_FILE_UNDER_ID: NamedDef = NamedDef::lid("PidLidFileUnderId", set::PSETID_ADDRESS, 0x8006, pt::LONG);
pub const LID_FILE_UNDER_LIST: NamedDef = NamedDef::lid("PidLidFileUnderList", set::PSETID_ADDRESS, 0x8026, pt::LONG | pt::MV);
pub const LID_F_INVITED: NamedDef = NamedDef::lid("PidLidFInvited", set::PSETID_APPOINTMENT, 0x8229, pt::BOOLEAN);
pub const LID_FLAG_REQUEST: NamedDef = NamedDef::lid("PidLidFlagRequest", set::PSETID_COMMON, 0x8530, pt::UNICODE);
pub const LID_FLAG_STRING: NamedDef = NamedDef::lid("PidLidFlagString", set::PSETID_COMMON, 0x85C0, pt::LONG);
pub const LID_FORWARD_INSTANCE: NamedDef = NamedDef::lid("PidLidForwardInstance", set::PSETID_APPOINTMENT, 0x820A, pt::BOOLEAN);
pub const LID_FORWARD_NOTIFICATION_RECIPIENTS: NamedDef = NamedDef::lid("PidLidForwardNotificationRecipients", set::PSETID_APPOINTMENT, 0x8261, pt::BINARY);
pub const LID_F_OTHERS_APPOINTMENT: NamedDef = NamedDef::lid("PidLidFOthersAppointment", set::PSETID_APPOINTMENT, 0x822F, pt::BOOLEAN);
pub const LID_FREE_BUSY_LOCATION: NamedDef = NamedDef::lid("PidLidFreeBusyLocation", set::PSETID_ADDRESS, 0x80D8, pt::UNICODE);
pub const LID_GLOBAL_OBJECT_ID: NamedDef = NamedDef::lid("PidLidGlobalObjectId", set::PSETID_MEETING, 0x3, pt::BINARY);
pub const LID_HAS_PICTURE: NamedDef = NamedDef::lid("PidLidHasPicture", set::PSETID_ADDRESS, 0x8015, pt::BOOLEAN);
pub const LID_HOME_ADDRESS: NamedDef = NamedDef::lid("PidLidHomeAddress", set::PSETID_ADDRESS, 0x801A, pt::UNICODE);
pub const LID_HOME_ADDRESS_COUNTRY_CODE: NamedDef = NamedDef::lid("PidLidHomeAddressCountryCode", set::PSETID_ADDRESS, 0x80DA, pt::UNICODE);
pub const LID_HTML: NamedDef = NamedDef::lid("PidLidHtml", set::PSETID_ADDRESS, 0x802B, pt::UNICODE);
pub const LID_I_CALENDAR_DAY_OF_WEEK_MASK: NamedDef = NamedDef::lid("PidLidICalendarDayOfWeekMask", set::PSETID_COMMON, 0x1001, pt::LONG);
pub const LID_INBOUND_I_CAL_STREAM: NamedDef = NamedDef::lid("PidLidInboundICalStream", set::PSETID_APPOINTMENT, 0x827A, pt::BINARY);
pub const LID_INFO_PATH_FORM_NAME: NamedDef = NamedDef::lid("PidLidInfoPathFormName", set::PSETID_COMMON, 0x85B1, pt::UNICODE);
pub const LID_INSTANT_MESSAGING_ADDRESS: NamedDef = NamedDef::lid("PidLidInstantMessagingAddress", set::PSETID_ADDRESS, 0x8062, pt::UNICODE);
pub const LID_INTENDED_BUSY_STATUS: NamedDef = NamedDef::lid("PidLidIntendedBusyStatus", set::PSETID_APPOINTMENT, 0x8224, pt::LONG);
pub const LID_INTERNET_ACCOUNT_NAME: NamedDef = NamedDef::lid("PidLidInternetAccountName", set::PSETID_COMMON, 0x8580, pt::UNICODE);
pub const LID_INTERNET_ACCOUNT_STAMP: NamedDef = NamedDef::lid("PidLidInternetAccountStamp", set::PSETID_COMMON, 0x8581, pt::UNICODE);
pub const LID_IS_CONTACT_LINKED: NamedDef = NamedDef::lid("PidLidIsContactLinked", set::PSETID_ADDRESS, 0x80E0, pt::BOOLEAN);
pub const LID_IS_EXCEPTION: NamedDef = NamedDef::lid("PidLidIsException", set::PSETID_MEETING, 0xA, pt::BOOLEAN);
pub const LID_IS_RECURRING: NamedDef = NamedDef::lid("PidLidIsRecurring", set::PSETID_MEETING, 0x5, pt::BOOLEAN);
pub const LID_IS_SILENT: NamedDef = NamedDef::lid("PidLidIsSilent", set::PSETID_MEETING, 0x4, pt::BOOLEAN);
pub const LID_LINKED_TASK_ITEMS: NamedDef = NamedDef::lid("PidLidLinkedTaskItems", set::PSETID_APPOINTMENT, 0x820C, pt::BINARY | pt::MV);
pub const LID_LOCATION: NamedDef = NamedDef::lid("PidLidLocation", set::PSETID_APPOINTMENT, 0x8208, pt::UNICODE);
pub const LID_LOG_DOCUMENT_POSTED: NamedDef = NamedDef::lid("PidLidLogDocumentPosted", set::PSETID_LOG, 0x8711, pt::BOOLEAN);
pub const LID_LOG_DOCUMENT_PRINTED: NamedDef = NamedDef::lid("PidLidLogDocumentPrinted", set::PSETID_LOG, 0x870E, pt::BOOLEAN);
pub const LID_LOG_DOCUMENT_ROUTED: NamedDef = NamedDef::lid("PidLidLogDocumentRouted", set::PSETID_LOG, 0x8710, pt::BOOLEAN);
pub const LID_LOG_DOCUMENT_SAVED: NamedDef = NamedDef::lid("PidLidLogDocumentSaved", set::PSETID_LOG, 0x870F, pt::BOOLEAN);
pub const LID_LOG_DURATION: NamedDef = NamedDef::lid("PidLidLogDuration", set::PSETID_LOG, 0x8707, pt::LONG);
pub const LID_LOG_END: NamedDef = NamedDef::lid("PidLidLogEnd", set::PSETID_LOG, 0x8708, pt::SYSTIME);
pub const LID_LOG_FLAGS: NamedDef = NamedDef::lid("PidLidLogFlags", set::PSETID_LOG, 0x870C, pt::LONG);
pub const LID_LOG_START: NamedDef = NamedDef::lid("PidLidLogStart", set::PSETID_LOG, 0x8706, pt::SYSTIME);
pub const LID_LOG_TYPE: NamedDef = NamedDef::lid("PidLidLogType", set::PSETID_LOG, 0x8700, pt::UNICODE);
pub const LID_LOG_TYPE_DESC: NamedDef = NamedDef::lid("PidLidLogTypeDesc", set::PSETID_LOG, 0x8712, pt::UNICODE);
pub const LID_MEETING_TYPE: NamedDef = NamedDef::lid("PidLidMeetingType", set::PSETID_MEETING, 0x26, pt::LONG);
pub const LID_MEETING_WORKSPACE_URL: NamedDef = NamedDef::lid("PidLidMeetingWorkspaceUrl", set::PSETID_APPOINTMENT, 0x8209, pt::UNICODE);
pub const LID_MONTH_INTERVAL: NamedDef = NamedDef::lid("PidLidMonthInterval", set::PSETID_MEETING, 0x13, pt::I2);
pub const LID_MONTH_OF_YEAR: NamedDef = NamedDef::lid("PidLidMonthOfYear", set::PSETID_COMMON, 0x1006, pt::LONG);
pub const LID_MONTH_OF_YEAR_MASK: NamedDef = NamedDef::lid("PidLidMonthOfYearMask", set::PSETID_MEETING, 0x17, pt::LONG);
pub const LID_NET_SHOW_URL: NamedDef = NamedDef::lid("PidLidNetShowUrl", set::PSETID_APPOINTMENT, 0x8248, pt::UNICODE);
pub const LID_NO_END_DATE_FLAG: NamedDef = NamedDef::lid("PidLidNoEndDateFlag", set::PSETID_COMMON, 0x100B, pt::BOOLEAN);
pub const LID_NON_SENDABLE_BCC: NamedDef = NamedDef::lid("PidLidNonSendableBcc", set::PSETID_COMMON, 0x8538, pt::UNICODE);
pub const LID_NON_SENDABLE_CC: NamedDef = NamedDef::lid("PidLidNonSendableCc", set::PSETID_COMMON, 0x8537, pt::UNICODE);
pub const LID_NON_SENDABLE_TO: NamedDef = NamedDef::lid("PidLidNonSendableTo", set::PSETID_COMMON, 0x8536, pt::UNICODE);
pub const LID_NON_SEND_BCC_TRACK_STATUS: NamedDef = NamedDef::lid("PidLidNonSendBccTrackStatus", set::PSETID_COMMON, 0x8545, pt::LONG | pt::MV);
pub const LID_NON_SEND_CC_TRACK_STATUS: NamedDef = NamedDef::lid("PidLidNonSendCcTrackStatus", set::PSETID_COMMON, 0x8544, pt::LONG | pt::MV);
pub const LID_NON_SEND_TO_TRACK_STATUS: NamedDef = NamedDef::lid("PidLidNonSendToTrackStatus", set::PSETID_COMMON, 0x8543, pt::LONG | pt::MV);
pub const LID_NOTE_COLOR: NamedDef = NamedDef::lid("PidLidNoteColor", set::PSETID_NOTE, 0x8B00, pt::LONG);
pub const LID_NOTE_HEIGHT: NamedDef = NamedDef::lid("PidLidNoteHeight", set::PSETID_NOTE, 0x8B03, pt::LONG);
pub const LID_NOTE_WIDTH: NamedDef = NamedDef::lid("PidLidNoteWidth", set::PSETID_NOTE, 0x8B02, pt::LONG);
pub const LID_NOTE_X: NamedDef = NamedDef::lid("PidLidNoteX", set::PSETID_NOTE, 0x8B04, pt::LONG);
pub const LID_NOTE_Y: NamedDef = NamedDef::lid("PidLidNoteY", set::PSETID_NOTE, 0x8B05, pt::LONG);
pub const LID_OCCURRENCES: NamedDef = NamedDef::lid("PidLidOccurrences", set::PSETID_COMMON, 0x1005, pt::LONG);
pub const LID_OLD_LOCATION: NamedDef = NamedDef::lid("PidLidOldLocation", set::PSETID_MEETING, 0x28, pt::UNICODE);
pub const LID_OLD_RECURRENCE_TYPE: NamedDef = NamedDef::lid("PidLidOldRecurrenceType", set::PSETID_MEETING, 0x18, pt::I2);
pub const LID_OLD_WHEN_END_WHOLE: NamedDef = NamedDef::lid("PidLidOldWhenEndWhole", set::PSETID_MEETING, 0x2A, pt::SYSTIME);
pub const LID_OLD_WHEN_START_WHOLE: NamedDef = NamedDef::lid("PidLidOldWhenStartWhole", set::PSETID_MEETING, 0x29, pt::SYSTIME);
pub const LID_ONLINE_PASSWORD: NamedDef = NamedDef::lid("PidLidOnlinePassword", set::PSETID_APPOINTMENT, 0x8249, pt::UNICODE);
pub const LID_OPTIONAL_ATTENDEES: NamedDef = NamedDef::lid("PidLidOptionalAttendees", set::PSETID_MEETING, 0x7, pt::UNICODE);
pub const LID_ORGANIZER_ALIAS: NamedDef = NamedDef::lid("PidLidOrganizerAlias", set::PSETID_APPOINTMENT, 0x8243, pt::UNICODE);
pub const LID_ORIGINAL_STORE_ENTRY_ID: NamedDef = NamedDef::lid("PidLidOriginalStoreEntryId", set::PSETID_APPOINTMENT, 0x8237, pt::BINARY);
pub const LID_OTHER_ADDRESS: NamedDef = NamedDef::lid("PidLidOtherAddress", set::PSETID_ADDRESS, 0x801C, pt::UNICODE);
pub const LID_OTHER_ADDRESS_COUNTRY_CODE: NamedDef = NamedDef::lid("PidLidOtherAddressCountryCode", set::PSETID_ADDRESS, 0x80DC, pt::UNICODE);
pub const LID_OWNER_CRITICAL_CHANGE: NamedDef = NamedDef::lid("PidLidOwnerCriticalChange", set::PSETID_MEETING, 0x1A, pt::SYSTIME);
pub const LID_OWNER_NAME: NamedDef = NamedDef::lid("PidLidOwnerName", set::PSETID_APPOINTMENT, 0x822E, pt::UNICODE);
pub const LID_PENDING_STATE_FOR_SITE_MAILBOX_DOCUMENT: NamedDef = NamedDef::lid("PidLidPendingStateForSiteMailboxDocument", set::PSETID_COMMON, 0x85E0, pt::LONG);
pub const LID_PERCENT_COMPLETE: NamedDef = NamedDef::lid("PidLidPercentComplete", set::PSETID_TASK, 0x8102, pt::DOUBLE);
pub const LID_POSTAL_ADDRESS_ID: NamedDef = NamedDef::lid("PidLidPostalAddressId", set::PSETID_ADDRESS, 0x8022, pt::LONG);
pub const LID_POST_RSS_CHANNEL: NamedDef = NamedDef::lid("PidLidPostRssChannel", set::PSETID_POSTRSS, 0x8904, pt::UNICODE);
pub const LID_POST_RSS_CHANNEL_LINK: NamedDef = NamedDef::lid("PidLidPostRssChannelLink", set::PSETID_POSTRSS, 0x8900, pt::UNICODE);
pub const LID_POST_RSS_ITEM_GUID: NamedDef = NamedDef::lid("PidLidPostRssItemGuid", set::PSETID_POSTRSS, 0x8903, pt::UNICODE);
pub const LID_POST_RSS_ITEM_HASH: NamedDef = NamedDef::lid("PidLidPostRssItemHash", set::PSETID_POSTRSS, 0x8902, pt::LONG);
pub const LID_POST_RSS_ITEM_LINK: NamedDef = NamedDef::lid("PidLidPostRssItemLink", set::PSETID_POSTRSS, 0x8901, pt::UNICODE);
pub const LID_POST_RSS_ITEM_XML: NamedDef = NamedDef::lid("PidLidPostRssItemXml", set::PSETID_POSTRSS, 0x8905, pt::UNICODE);
pub const LID_POST_RSS_SUBSCRIPTION: NamedDef = NamedDef::lid("PidLidPostRssSubscription", set::PSETID_POSTRSS, 0x8906, pt::UNICODE);
pub const LID_PRIVATE: NamedDef = NamedDef::lid("PidLidPrivate", set::PSETID_COMMON, 0x8506, pt::BOOLEAN);
pub const LID_PROMPT_SEND_UPDATE: NamedDef = NamedDef::lid("PidLidPromptSendUpdate", set::PSETID_COMMON, 0x8045, pt::BOOLEAN);
pub const LID_RECURRENCE_DURATION: NamedDef = NamedDef::lid("PidLidRecurrenceDuration", set::PSETID_COMMON, 0x100D, pt::LONG);
pub const LID_RECURRENCE_PATTERN: NamedDef = NamedDef::lid("PidLidRecurrencePattern", set::PSETID_APPOINTMENT, 0x8232, pt::UNICODE);
pub const LID_RECURRENCE_TYPE: NamedDef = NamedDef::lid("PidLidRecurrenceType", set::PSETID_APPOINTMENT, 0x8231, pt::LONG);
pub const LID_RECURRING: NamedDef = NamedDef::lid("PidLidRecurring", set::PSETID_APPOINTMENT, 0x8223, pt::BOOLEAN);
pub const LID_REFERENCE_ENTRY_ID: NamedDef = NamedDef::lid("PidLidReferenceEntryId", set::PSETID_COMMON, 0x85BD, pt::BINARY);
pub const LID_REMINDER_DELTA: NamedDef = NamedDef::lid("PidLidReminderDelta", set::PSETID_COMMON, 0x8501, pt::LONG);
pub const LID_REMINDER_FILE_PARAMETER: NamedDef = NamedDef::lid("PidLidReminderFileParameter", set::PSETID_COMMON, 0x851F, pt::UNICODE);
pub const LID_REMINDER_OVERRIDE: NamedDef = NamedDef::lid("PidLidReminderOverride", set::PSETID_COMMON, 0x851C, pt::BOOLEAN);
pub const LID_REMINDER_PLAY_SOUND: NamedDef = NamedDef::lid("PidLidReminderPlaySound", set::PSETID_COMMON, 0x851E, pt::BOOLEAN);
pub const LID_REMINDER_SET: NamedDef = NamedDef::lid("PidLidReminderSet", set::PSETID_COMMON, 0x8503, pt::BOOLEAN);
pub const LID_REMINDER_SIGNAL_TIME: NamedDef = NamedDef::lid("PidLidReminderSignalTime", set::PSETID_COMMON, 0x8560, pt::SYSTIME);
pub const LID_REMINDER_TIME: NamedDef = NamedDef::lid("PidLidReminderTime", set::PSETID_COMMON, 0x8502, pt::SYSTIME);
pub const LID_REMINDER_TIME_DATE: NamedDef = NamedDef::lid("PidLidReminderTimeDate", set::PSETID_COMMON, 0x8505, pt::SYSTIME);
pub const LID_REMINDER_TIME_TIME: NamedDef = NamedDef::lid("PidLidReminderTimeTime", set::PSETID_COMMON, 0x8504, pt::SYSTIME);
pub const LID_REMINDER_TYPE: NamedDef = NamedDef::lid("PidLidReminderType", set::PSETID_COMMON, 0x851D, pt::LONG);
pub const LID_REMOTE_STATUS: NamedDef = NamedDef::lid("PidLidRemoteStatus", set::PSETID_COMMON, 0x8511, pt::LONG);
pub const LID_REQUIRED_ATTENDEES: NamedDef = NamedDef::lid("PidLidRequiredAttendees", set::PSETID_MEETING, 0x6, pt::UNICODE);
pub const LID_RESOURCE_ATTENDEES: NamedDef = NamedDef::lid("PidLidResourceAttendees", set::PSETID_MEETING, 0x8, pt::UNICODE);
pub const LID_RESPONSE_STATUS: NamedDef = NamedDef::lid("PidLidResponseStatus", set::PSETID_APPOINTMENT, 0x8218, pt::LONG);
pub const LID_SERVER_PROCESSED: NamedDef = NamedDef::lid("PidLidServerProcessed", set::PSETID_CALENDARASSISTANT, 0x85CC, pt::BOOLEAN);
pub const LID_SERVER_PROCESSING_ACTIONS: NamedDef = NamedDef::lid("PidLidServerProcessingActions", set::PSETID_CALENDARASSISTANT, 0x85CD, pt::LONG);
pub const LID_SHARING_ANONYMITY: NamedDef = NamedDef::lid("PidLidSharingAnonymity", set::PSETID_SHARING, 0x8A19, pt::LONG);
pub const LID_SHARING_BINDING_ENTRY_ID: NamedDef = NamedDef::lid("PidLidSharingBindingEntryId", set::PSETID_SHARING, 0x8A2D, pt::BINARY);
pub const LID_SHARING_BROWSE_URL: NamedDef = NamedDef::lid("PidLidSharingBrowseUrl", set::PSETID_SHARING, 0x8A51, pt::UNICODE);
pub const LID_SHARING_CAPABILITIES: NamedDef = NamedDef::lid("PidLidSharingCapabilities", set::PSETID_SHARING, 0x8A17, pt::LONG);
pub const LID_SHARING_CONFIGURATION_URL: NamedDef = NamedDef::lid("PidLidSharingConfigurationUrl", set::PSETID_SHARING, 0x8A24, pt::UNICODE);
pub const LID_SHARING_DATA_RANGE_END: NamedDef = NamedDef::lid("PidLidSharingDataRangeEnd", set::PSETID_SHARING, 0x8A45, pt::SYSTIME);
pub const LID_SHARING_DATA_RANGE_START: NamedDef = NamedDef::lid("PidLidSharingDataRangeStart", set::PSETID_SHARING, 0x8A44, pt::SYSTIME);
pub const LID_SHARING_DETAIL: NamedDef = NamedDef::lid("PidLidSharingDetail", set::PSETID_SHARING, 0x8A2B, pt::LONG);
pub const LID_SHARING_EXTENSION_XML: NamedDef = NamedDef::lid("PidLidSharingExtensionXml", set::PSETID_SHARING, 0x8A21, pt::UNICODE);
pub const LID_SHARING_FILTER: NamedDef = NamedDef::lid("PidLidSharingFilter", set::PSETID_SHARING, 0x8A13, pt::BINARY);
pub const LID_SHARING_FLAGS: NamedDef = NamedDef::lid("PidLidSharingFlags", set::PSETID_SHARING, 0x8A0A, pt::LONG);
pub const LID_SHARING_FLAVOR: NamedDef = NamedDef::lid("PidLidSharingFlavor", set::PSETID_SHARING, 0x8A18, pt::LONG);
pub const LID_SHARING_FOLDER_ENTRY_ID: NamedDef = NamedDef::lid("PidLidSharingFolderEntryId", set::PSETID_SHARING, 0x8A15, pt::BINARY);
pub const LID_SHARING_INDEX_ENTRY_ID: NamedDef = NamedDef::lid("PidLidSharingIndexEntryId", set::PSETID_SHARING, 0x8A2E, pt::BINARY);
pub const LID_SHARING_INITIATOR_ENTRY_ID: NamedDef = NamedDef::lid("PidLidSharingInitiatorEntryId", set::PSETID_SHARING, 0x8A09, pt::BINARY);
pub const LID_SHARING_INITIATOR_NAME: NamedDef = NamedDef::lid("PidLidSharingInitiatorName", set::PSETID_SHARING, 0x8A07, pt::UNICODE);
pub const LID_SHARING_INITIATOR_SMTP: NamedDef = NamedDef::lid("PidLidSharingInitiatorSmtp", set::PSETID_SHARING, 0x8A08, pt::UNICODE);
pub const LID_SHARING_INSTANCE_GUID: NamedDef = NamedDef::lid("PidLidSharingInstanceGuid", set::PSETID_SHARING, 0x8A1C, pt::BINARY);
pub const LID_SHARING_LAST_AUTO_SYNC_TIME: NamedDef = NamedDef::lid("PidLidSharingLastAutoSyncTime", set::PSETID_SHARING, 0x8A55, pt::SYSTIME);
pub const LID_SHARING_LAST_SYNC_TIME: NamedDef = NamedDef::lid("PidLidSharingLastSyncTime", set::PSETID_SHARING, 0x8A1F, pt::SYSTIME);
pub const LID_SHARING_LOCAL_COMMENT: NamedDef = NamedDef::lid("PidLidSharingLocalComment", set::PSETID_SHARING, 0x8A4D, pt::UNICODE);
pub const LID_SHARING_LOCAL_LAST_MODIFICATION_TIME: NamedDef = NamedDef::lid("PidLidSharingLocalLastModificationTime", set::PSETID_SHARING, 0x8A23, pt::SYSTIME);
pub const LID_SHARING_LOCAL_NAME: NamedDef = NamedDef::lid("PidLidSharingLocalName", set::PSETID_SHARING, 0x8A0F, pt::UNICODE);
pub const LID_SHARING_LOCAL_PATH: NamedDef = NamedDef::lid("PidLidSharingLocalPath", set::PSETID_SHARING, 0x8A0E, pt::UNICODE);
pub const LID_SHARING_LOCAL_STORE_UID: NamedDef = NamedDef::lid("PidLidSharingLocalStoreUid", set::PSETID_SHARING, 0x8A49, pt::UNICODE);
pub const LID_SHARING_LOCAL_TYPE: NamedDef = NamedDef::lid("PidLidSharingLocalType", set::PSETID_SHARING, 0x8A14, pt::UNICODE);
pub const LID_SHARING_LOCAL_UID: NamedDef = NamedDef::lid("PidLidSharingLocalUid", set::PSETID_SHARING, 0x8A10, pt::UNICODE);
pub const LID_SHARING_ORIGINAL_MESSAGE_ENTRY_ID: NamedDef = NamedDef::lid("PidLidSharingOriginalMessageEntryId", set::PSETID_SHARING, 0x8A29, pt::BINARY);
pub const LID_SHARING_PARENT_BINDING_ENTRY_ID: NamedDef = NamedDef::lid("PidLidSharingParentBindingEntryId", set::PSETID_SHARING, 0x8A5C, pt::BINARY);
pub const LID_SHARING_PARTICIPANTS: NamedDef = NamedDef::lid("PidLidSharingParticipants", set::PSETID_SHARING, 0x8A1E, pt::UNICODE);
pub const LID_SHARING_PERMISSIONS: NamedDef = NamedDef::lid("PidLidSharingPermissions", set::PSETID_SHARING, 0x8A1B, pt::LONG);
pub const LID_SHARING_PROVIDER_EXTENSION: NamedDef = NamedDef::lid("PidLidSharingProviderExtension", set::PSETID_SHARING, 0x8A0B, pt::UNICODE);
pub const LID_SHARING_PROVIDER_GUID: NamedDef = NamedDef::lid("PidLidSharingProviderGuid", set::PSETID_SHARING, 0x8A01, pt::BINARY);
pub const LID_SHARING_PROVIDER_NAME: NamedDef = NamedDef::lid("PidLidSharingProviderName", set::PSETID_SHARING, 0x8A02, pt::UNICODE);
pub const LID_SHARING_PROVIDER_URL: NamedDef = NamedDef::lid("PidLidSharingProviderUrl", set::PSETID_SHARING, 0x8A03, pt::UNICODE);
pub const LID_SHARING_RANGE_END: NamedDef = NamedDef::lid("PidLidSharingRangeEnd", set::PSETID_SHARING, 0x8A47, pt::LONG);
pub const LID_SHARING_RANGE_START: NamedDef = NamedDef::lid("PidLidSharingRangeStart", set::PSETID_SHARING, 0x8A46, pt::LONG);
pub const LID_SHARING_RECIPROCATION: NamedDef = NamedDef::lid("PidLidSharingReciprocation", set::PSETID_SHARING, 0x8A1A, pt::LONG);
pub const LID_SHARING_REMOTE_BYTE_SIZE: NamedDef = NamedDef::lid("PidLidSharingRemoteByteSize", set::PSETID_SHARING, 0x8A4B, pt::LONG);
pub const LID_SHARING_REMOTE_COMMENT: NamedDef = NamedDef::lid("PidLidSharingRemoteComment", set::PSETID_SHARING, 0x8A2F, pt::UNICODE);
pub const LID_SHARING_REMOTE_CRC: NamedDef = NamedDef::lid("PidLidSharingRemoteCrc", set::PSETID_SHARING, 0x8A4C, pt::LONG);
pub const LID_SHARING_REMOTE_LAST_MODIFICATION_TIME: NamedDef = NamedDef::lid("PidLidSharingRemoteLastModificationTime", set::PSETID_SHARING, 0x8A22, pt::SYSTIME);
pub const LID_SHARING_REMOTE_MESSAGE_COUNT: NamedDef = NamedDef::lid("PidLidSharingRemoteMessageCount", set::PSETID_SHARING, 0x8A4F, pt::LONG);
pub const LID_SHARING_REMOTE_NAME: NamedDef = NamedDef::lid("PidLidSharingRemoteName", set::PSETID_SHARING, 0x8A05, pt::UNICODE);
pub const LID_SHARING_REMOTE_PASS: NamedDef = NamedDef::lid("PidLidSharingRemotePass", set::PSETID_SHARING, 0x8A0D, pt::UNICODE);
pub const LID_SHARING_REMOTE_PATH: NamedDef = NamedDef::lid("PidLidSharingRemotePath", set::PSETID_SHARING, 0x8A04, pt::UNICODE);
pub const LID_SHARING_REMOTE_STORE_UID: NamedDef = NamedDef::lid("PidLidSharingRemoteStoreUid", set::PSETID_SHARING, 0x8A48, pt::UNICODE);
pub const LID_SHARING_REMOTE_TYPE: NamedDef = NamedDef::lid("PidLidSharingRemoteType", set::PSETID_SHARING, 0x8A1D, pt::UNICODE);
pub const LID_SHARING_REMOTE_UID: NamedDef = NamedDef::lid("PidLidSharingRemoteUid", set::PSTID_SHARING, 0x8A06, pt::UNICODE);
pub const LID_SHARING_REMOTE_USER: NamedDef = NamedDef::lid("PidLidSharingRemoteUser", set::PSETID_SHARING, 0x8A0C, pt::UNICODE);
pub const LID_SHARING_REMOTE_VERSION: NamedDef = NamedDef::lid("PidLidSharingRemoteVersion", set::PSETID_SHARING, 0x8A5B, pt::UNICODE);
pub const LID_SHARING_RESPONSE_TIME: NamedDef = NamedDef::lid("PidLidSharingResponseTime", set::PSETID_SHARING, 0x8A28, pt::SYSTIME);
pub const LID_SHARING_RESPONSE_TYPE: NamedDef = NamedDef::lid("PidLidSharingResponseType", set::PSETID_SHARING, 0x8A27, pt::LONG);
pub const LID_SHARING_ROAM_LOG: NamedDef = NamedDef::lid("PidLidSharingRoamLog", set::PSETID_SHARING, 0x8A4E, pt::LONG);
pub const LID_SHARING_START: NamedDef = NamedDef::lid("PidLidSharingStart", set::PSETID_SHARING, 0x8A25, pt::SYSTIME);
pub const LID_SHARING_STATUS: NamedDef = NamedDef::lid("PidLidSharingStatus", set::PSETID_SHARING, 0x8A00, pt::LONG);
pub const LID_SHARING_STOP: NamedDef = NamedDef::lid("PidLidSharingStop", set::PSETID_SHARING, 0x8A26, pt::SYSTIME);
pub const LID_SHARING_SYNC_FLAGS: NamedDef = NamedDef::lid("PidLidSharingSyncFlags", set::PSETID_SHARING, 0x8A60, pt::LONG);
pub const LID_SHARING_SYNC_INTERVAL: NamedDef = NamedDef::lid("PidLidSharingSyncInterval", set::PSETID_SHARING, 0x8A2A, pt::LONG);
pub const LID_SHARING_TIME_TO_LIVE: NamedDef = NamedDef::lid("PidLidSharingTimeToLive", set::PSETID_SHARING, 0x8A2C, pt::LONG);
pub const LID_SHARING_TIME_TO_LIVE_AUTO: NamedDef = NamedDef::lid("PidLidSharingTimeToLiveAuto", set::PSETID_SHARING, 0x8A56, pt::LONG);
pub const LID_SHARING_WORKING_HOURS_DAYS: NamedDef = NamedDef::lid("PidLidSharingWorkingHoursDays", set::PSETID_SHARING, 0x8A42, pt::LONG);
pub const LID_SHARING_WORKING_HOURS_END: NamedDef = NamedDef::lid("PidLidSharingWorkingHoursEnd", set::PSETID_SHARING, 0x8A41, pt::SYSTIME);
pub const LID_SHARING_WORKING_HOURS_START: NamedDef = NamedDef::lid("PidLidSharingWorkingHoursStart", set::PSETID_SHARING, 0x8A40, pt::SYSTIME);
pub const LID_SHARING_WORKING_HOURS_TIME_ZONE: NamedDef = NamedDef::lid("PidLidSharingWorkingHoursTimeZone", set::PSETID_SHARING, 0x8A43, pt::BINARY);
pub const LID_SIDE_EFFECTS: NamedDef = NamedDef::lid("PidLidSideEffects", set::PSETID_COMMON, 0x8510, pt::LONG);
pub const LID_SINGLE_BODY_I_CAL: NamedDef = NamedDef::lid("PidLidSingleBodyICal", set::PSETID_APPOINTMENT, 0x827B, pt::BOOLEAN);
pub const LID_SMART_NO_ATTACH: NamedDef = NamedDef::lid("PidLidSmartNoAttach", set::PSETID_COMMON, 0x8514, pt::BOOLEAN);
pub const LID_SPAM_ORIGINAL_FOLDER: NamedDef = NamedDef::lid("PidLidSpamOriginalFolder", set::PSETID_COMMON, 0x859C, pt::BINARY);
pub const LID_START_RECURRENCE_DATE: NamedDef = NamedDef::lid("PidLidStartRecurrenceDate", set::PSETID_MEETING, 0xD, pt::LONG);
pub const LID_START_RECURRENCE_TIME: NamedDef = NamedDef::lid("PidLidStartRecurrenceTime", set::PSETID_MEETING, 0xE, pt::LONG);
pub const LID_TASK_ACCEPTANCE_STATE: NamedDef = NamedDef::lid("PidLidTaskAcceptanceState", set::PSETID_TASK, 0x812A, pt::LONG);
pub const LID_TASK_ACCEPTED: NamedDef = NamedDef::lid("PidLidTaskAccepted", set::PSETID_TASK, 0x8108, pt::BOOLEAN);
pub const LID_TASK_ACTUAL_EFFORT: NamedDef = NamedDef::lid("PidLidTaskActualEffort", set::PSETID_TASK, 0x8110, pt::LONG);
pub const LID_TASK_ASSIGNER: NamedDef = NamedDef::lid("PidLidTaskAssigner", set::PSETID_TASK, 0x8121, pt::UNICODE);
pub const LID_TASK_ASSIGNERS: NamedDef = NamedDef::lid("PidLidTaskAssigners", set::PSETID_TASK, 0x8117, pt::BINARY);
pub const LID_TASK_COMPLETE: NamedDef = NamedDef::lid("PidLidTaskComplete", set::PSETID_TASK, 0x811C, pt::BOOLEAN);
pub const LID_TASK_CUSTOM_FLAGS: NamedDef = NamedDef::lid("PidLidTaskCustomFlags", set::PSETID_TASK, 0x8139, pt::LONG);
pub const LID_TASK_DATE_COMPLETED: NamedDef = NamedDef::lid("PidLidTaskDateCompleted", set::PSETID_TASK, 0x810F, pt::SYSTIME);
pub const LID_TASK_DEAD_OCCURRENCE: NamedDef = NamedDef::lid("PidLidTaskDeadOccurrence", set::PSETID_TASK, 0x8109, pt::BOOLEAN);
pub const LID_TASK_DUE_DATE: NamedDef = NamedDef::lid("PidLidTaskDueDate", set::PSETID_TASK, 0x8105, pt::SYSTIME);
pub const LID_TASK_ESTIMATED_EFFORT: NamedDef = NamedDef::lid("PidLidTaskEstimatedEffort", set::PSETID_TASK, 0x8111, pt::LONG);
pub const LID_TASK_F_CREATOR: NamedDef = NamedDef::lid("PidLidTaskFCreator", set::PSETID_TASK, 0x811E, pt::BOOLEAN);
pub const LID_TASK_F_FIX_OFFLINE: NamedDef = NamedDef::lid("PidLidTaskFFixOffline", set::PSETID_TASK, 0x812C, pt::BOOLEAN);
pub const LID_TASK_F_RECURRING: NamedDef = NamedDef::lid("PidLidTaskFRecurring", set::PSETID_TASK, 0x8126, pt::BOOLEAN);
pub const LID_TASK_GLOBAL_ID: NamedDef = NamedDef::lid("PidLidTaskGlobalId", set::PSETID_COMMON, 0x8519, pt::BINARY);
pub const LID_TASK_HISTORY: NamedDef = NamedDef::lid("PidLidTaskHistory", set::PSETID_TASK, 0x811A, pt::LONG);
pub const LID_TASK_LAST_DELEGATE: NamedDef = NamedDef::lid("PidLidTaskLastDelegate", set::PSETID_TASK, 0x8125, pt::UNICODE);
pub const LID_TASK_LAST_UPDATE: NamedDef = NamedDef::lid("PidLidTaskLastUpdate", set::PSETID_TASK, 0x8115, pt::SYSTIME);
pub const LID_TASK_LAST_USER: NamedDef = NamedDef::lid("PidLidTaskLastUser", set::PSETID_TASK, 0x8122, pt::UNICODE);
pub const LID_TASK_MODE: NamedDef = NamedDef::lid("PidLidTaskMode", set::PSETID_COMMON, 0x8518, pt::LONG);
pub const LID_TASK_MULTIPLE_RECIPIENTS: NamedDef = NamedDef::lid("PidLidTaskMultipleRecipients", set::PSETID_TASK, 0x8120, pt::LONG);
pub const LID_TASK_NO_COMPUTE: NamedDef = NamedDef::lid("PidLidTaskNoCompute", set::PSETID_TASK, 0x8124, pt::BOOLEAN);
pub const LID_TASK_ORDINAL: NamedDef = NamedDef::lid("PidLidTaskOrdinal", set::PSETID_TASK, 0x8123, pt::LONG);
pub const LID_TASK_OWNER: NamedDef = NamedDef::lid("PidLidTaskOwner", set::PSETID_TASK, 0x811F, pt::UNICODE);
pub const LID_TASK_OWNERSHIP: NamedDef = NamedDef::lid("PidLidTaskOwnership", set::PSETID_TASK, 0x8129, pt::LONG);
pub const LID_TASK_RECURRENCE: NamedDef = NamedDef::lid("PidLidTaskRecurrence", set::PSETID_TASK, 0x8116, pt::BINARY);
pub const LID_TASK_RESET_REMINDER: NamedDef = NamedDef::lid("PidLidTaskResetReminder", set::PSETID_TASK, 0x8107, pt::BOOLEAN);
pub const LID_TASK_ROLE: NamedDef = NamedDef::lid("PidLidTaskRole", set::PSETID_TASK, 0x8127, pt::UNICODE);
pub const LID_TASK_START_DATE: NamedDef = NamedDef::lid("PidLidTaskStartDate", set::PSETID_TASK, 0x8104, pt::SYSTIME);
pub const LID_TASK_STATE: NamedDef = NamedDef::lid("PidLidTaskState", set::PSETID_TASK, 0x8113, pt::LONG);
pub const LID_TASK_STATUS: NamedDef = NamedDef::lid("PidLidTaskStatus", set::PSETID_TASK, 0x8101, pt::LONG);
pub const LID_TASK_STATUS_ON_COMPLETE: NamedDef = NamedDef::lid("PidLidTaskStatusOnComplete", set::PSETID_TASK, 0x8119, pt::BOOLEAN);
pub const LID_TASK_UPDATES: NamedDef = NamedDef::lid("PidLidTaskUpdates", set::PSETID_TASK, 0x811B, pt::BOOLEAN);
pub const LID_TASK_VERSION: NamedDef = NamedDef::lid("PidLidTaskVersion", set::PSETID_TASK, 0x8112, pt::LONG);
pub const LID_TEAM_TASK: NamedDef = NamedDef::lid("PidLidTeamTask", set::PSETID_TASK, 0x8103, pt::BOOLEAN);
pub const LID_TIME_ZONE: NamedDef = NamedDef::lid("PidLidTimeZone", set::PSETID_MEETING, 0xC, pt::LONG);
pub const LID_TIME_ZONE_DESCRIPTION: NamedDef = NamedDef::lid("PidLidTimeZoneDescription", set::PSETID_APPOINTMENT, 0x8234, pt::UNICODE);
pub const LID_TIME_ZONE_STRUCT: NamedDef = NamedDef::lid("PidLidTimeZoneStruct", set::PSETID_APPOINTMENT, 0x8233, pt::BINARY);
pub const LID_TO_ATTENDEES_STRING: NamedDef = NamedDef::lid("PidLidToAttendeesString", set::PSETID_APPOINTMENT, 0x823B, pt::UNICODE);
pub const LID_TO_DO_ORDINAL_DATE: NamedDef = NamedDef::lid("PidLidToDoOrdinalDate", set::PSETID_COMMON, 0x85A0, pt::SYSTIME);
pub const LID_TO_DO_SUB_ORDINAL: NamedDef = NamedDef::lid("PidLidToDoSubOrdinal", set::PSETID_COMMON, 0x85A1, pt::UNICODE);
pub const LID_TO_DO_TITLE: NamedDef = NamedDef::lid("PidLidToDoTitle", set::PSETID_COMMON, 0x85A4, pt::UNICODE);
pub const LID_USE_TNEF: NamedDef = NamedDef::lid("PidLidUseTnef", set::PSETID_COMMON, 0x8582, pt::BOOLEAN);
pub const LID_VALID_FLAG_STRING_PROOF: NamedDef = NamedDef::lid("PidLidValidFlagStringProof", set::PSETID_COMMON, 0x85BF, pt::SYSTIME);
pub const LID_VERB_RESPONSE: NamedDef = NamedDef::lid("PidLidVerbResponse", set::PSETID_COMMON, 0x8524, pt::UNICODE);
pub const LID_VERB_STREAM: NamedDef = NamedDef::lid("PidLidVerbStream", set::PSETID_COMMON, 0x8520, pt::BINARY);
pub const LID_WEDDING_ANNIVERSARY_LOCAL: NamedDef = NamedDef::lid("PidLidWeddingAnniversaryLocal", set::PSETID_ADDRESS, 0x80DF, pt::SYSTIME);
pub const LID_WEEK_INTERVAL: NamedDef = NamedDef::lid("PidLidWeekInterval", set::PSETID_MEETING, 0x12, pt::I2);
pub const LID_WHERE: NamedDef = NamedDef::lid("PidLidWhere", set::PSETID_MEETING, 0x2, pt::UNICODE);
pub const LID_WORK_ADDRESS: NamedDef = NamedDef::lid("PidLidWorkAddress", set::PSETID_ADDRESS, 0x801B, pt::UNICODE);
pub const LID_WORK_ADDRESS_CITY: NamedDef = NamedDef::lid("PidLidWorkAddressCity", set::PSETID_ADDRESS, 0x8046, pt::UNICODE);
pub const LID_WORK_ADDRESS_COUNTRY: NamedDef = NamedDef::lid("PidLidWorkAddressCountry", set::PSETID_ADDRESS, 0x8049, pt::UNICODE);
pub const LID_WORK_ADDRESS_COUNTRY_CODE: NamedDef = NamedDef::lid("PidLidWorkAddressCountryCode", set::PSETID_ADDRESS, 0x80DB, pt::UNICODE);
pub const LID_WORK_ADDRESS_POSTAL_CODE: NamedDef = NamedDef::lid("PidLidWorkAddressPostalCode", set::PSETID_ADDRESS, 0x8048, pt::UNICODE);
pub const LID_WORK_ADDRESS_POST_OFFICE_BOX: NamedDef = NamedDef::lid("PidLidWorkAddressPostOfficeBox", set::PSETID_ADDRESS, 0x804A, pt::UNICODE);
pub const LID_WORK_ADDRESS_STATE: NamedDef = NamedDef::lid("PidLidWorkAddressState", set::PSETID_ADDRESS, 0x8047, pt::UNICODE);
pub const LID_WORK_ADDRESS_STREET: NamedDef = NamedDef::lid("PidLidWorkAddressStreet", set::PSETID_ADDRESS, 0x8045, pt::UNICODE);
pub const LID_YEAR_INTERVAL: NamedDef = NamedDef::lid("PidLidYearInterval", set::PSETID_MEETING, 0x14, pt::I2);
pub const LID_YOMI_COMPANY_NAME: NamedDef = NamedDef::lid("PidLidYomiCompanyName", set::PSETID_ADDRESS, 0x802E, pt::UNICODE);
pub const LID_YOMI_FIRST_NAME: NamedDef = NamedDef::lid("PidLidYomiFirstName", set::PSETID_ADDRESS, 0x802C, pt::UNICODE);
pub const LID_YOMI_LAST_NAME: NamedDef = NamedDef::lid("PidLidYomiLastName", set::PSETID_ADDRESS, 0x802D, pt::UNICODE);
pub const NAME_ACCEPT_LANGUAGE: NamedDef = NamedDef::name("PidNameAcceptLanguage", set::PS_INTERNET_HEADERS, "Accept-Language", pt::UNICODE);
pub const NAME_APPLICATION_NAME: NamedDef = NamedDef::name("PidNameApplicationName", set::PS_PUBLIC_STRINGS, "AppName", pt::UNICODE);
pub const NAME_ATTACHMENT_MAC_CONTENT_TYPE: NamedDef = NamedDef::name("PidNameAttachmentMacContentType", set::PSETID_ATTACHMENT, "AttachmentMacContentType", pt::UNICODE);
pub const NAME_ATTACHMENT_MAC_INFO: NamedDef = NamedDef::name("PidNameAttachmentMacInfo", set::PSETID_ATTACHMENT, "AttachmentMacInfo", pt::BINARY);
pub const NAME_ATTACHMENT_ORIGINAL_PERMISSION_TYPE: NamedDef = NamedDef::name("PidNameAttachmentOriginalPermissionType", set::PSETID_ATTACHMENT, "AttachmentOriginalPermissionType", pt::LONG);
pub const NAME_ATTACHMENT_PERMISSION_TYPE: NamedDef = NamedDef::name("PidNameAttachmentPermissionType", set::PSETID_ATTACHMENT, "AttachmentPermissionType", pt::LONG);
pub const NAME_ATTACHMENT_PROVIDER_TYPE: NamedDef = NamedDef::name("PidNameAttachmentProviderType", set::PSETID_ATTACHMENT, "AttachmentProviderType", pt::UNICODE);
pub const NAME_AUDIO_NOTES: NamedDef = NamedDef::name("PidNameAudioNotes", set::PSETID_UNIFIEDMESSAGING, "UMAudioNotes", pt::UNICODE);
pub const NAME_AUTHOR: NamedDef = NamedDef::name("PidNameAuthor", set::PS_PUBLIC_STRINGS, "Author", pt::UNICODE);
pub const NAME_AUTOMATIC_SPEECH_RECOGNITION_DATA: NamedDef = NamedDef::name("PidNameAutomaticSpeechRecognitionData", set::PSETID_UNIFIEDMESSAGING, "AsrData", pt::BINARY);
pub const NAME_BYTE_COUNT: NamedDef = NamedDef::name("PidNameByteCount", set::PS_PUBLIC_STRINGS, "ByteCount", pt::LONG);
pub const NAME_CALENDAR_ATTENDEE_ROLE: NamedDef = NamedDef::name("PidNameCalendarAttendeeRole", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:attendeerole", pt::LONG);
pub const NAME_CALENDAR_BUSYSTATUS: NamedDef = NamedDef::name("PidNameCalendarBusystatus", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:busystatus", pt::UNICODE);
pub const NAME_CALENDAR_CONTACT: NamedDef = NamedDef::name("PidNameCalendarContact", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:contact", pt::UNICODE);
pub const NAME_CALENDAR_CONTACT_URL: NamedDef = NamedDef::name("PidNameCalendarContactUrl", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:contacturl", pt::UNICODE);
pub const NAME_CALENDAR_CREATED: NamedDef = NamedDef::name("PidNameCalendarCreated", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:created", pt::SYSTIME);
pub const NAME_CALENDAR_DESCRIPTION_URL: NamedDef = NamedDef::name("PidNameCalendarDescriptionUrl", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:descriptionurl", pt::UNICODE);
pub const NAME_CALENDAR_DURATION: NamedDef = NamedDef::name("PidNameCalendarDuration", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:duration", pt::LONG);
pub const NAME_CALENDAR_EXCEPTION_DATE: NamedDef = NamedDef::name("PidNameCalendarExceptionDate", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:exdate", pt::SYSTIME | pt::MV);
pub const NAME_CALENDAR_EXCEPTION_RULE: NamedDef = NamedDef::name("PidNameCalendarExceptionRule", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:exrule", pt::UNICODE | pt::MV);
pub const NAME_CALENDAR_GEO_LATITUDE: NamedDef = NamedDef::name("PidNameCalendarGeoLatitude", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:geolatitude", pt::DOUBLE);
pub const NAME_CALENDAR_GEO_LONGITUDE: NamedDef = NamedDef::name("PidNameCalendarGeoLongitude", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:geolongitude", pt::DOUBLE);
pub const NAME_CALENDAR_INSTANCE_TYPE: NamedDef = NamedDef::name("PidNameCalendarInstanceType", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:instancetype", pt::LONG);
pub const NAME_CALENDAR_IS_ORGANIZER: NamedDef = NamedDef::name("PidNameCalendarIsOrganizer", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:isorganizer", pt::BOOLEAN);
pub const NAME_CALENDAR_LAST_MODIFIED: NamedDef = NamedDef::name("PidNameCalendarLastModified", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:lastmodified", pt::SYSTIME);
pub const NAME_CALENDAR_LOCATION_URL: NamedDef = NamedDef::name("PidNameCalendarLocationUrl", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:locationurl", pt::UNICODE);
pub const NAME_CALENDAR_MEETING_STATUS: NamedDef = NamedDef::name("PidNameCalendarMeetingStatus", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:meetingstatus", pt::UNICODE);
pub const NAME_CALENDAR_METHOD: NamedDef = NamedDef::name("PidNameCalendarMethod", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:method", pt::UNICODE);
pub const NAME_CALENDAR_PRODUCT_ID: NamedDef = NamedDef::name("PidNameCalendarProductId", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:prodid", pt::UNICODE);
pub const NAME_CALENDAR_RECURRENCE_ID_RANGE: NamedDef = NamedDef::name("PidNameCalendarRecurrenceIdRange", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:recurrenceidrange", pt::UNICODE);
pub const NAME_CALENDAR_REMINDER_OFFSET: NamedDef = NamedDef::name("PidNameCalendarReminderOffset", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:reminderoffset", pt::LONG);
pub const NAME_CALENDAR_RESOURCES: NamedDef = NamedDef::name("PidNameCalendarResources", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:resources", pt::UNICODE);
pub const NAME_CALENDAR_RSVP: NamedDef = NamedDef::name("PidNameCalendarRsvp", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:rsvp", pt::BOOLEAN);
pub const NAME_CALENDAR_SEQUENCE: NamedDef = NamedDef::name("PidNameCalendarSequence", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:sequence", pt::LONG);
pub const NAME_CALENDAR_TIME_ZONE: NamedDef = NamedDef::name("PidNameCalendarTimeZone", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:timezone", pt::UNICODE);
pub const NAME_CALENDAR_TIME_ZONE_ID: NamedDef = NamedDef::name("PidNameCalendarTimeZoneId", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:timezoneid", pt::LONG);
pub const NAME_CALENDAR_TRANSPARENT: NamedDef = NamedDef::name("PidNameCalendarTransparent", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:transparent", pt::UNICODE);
pub const NAME_CALENDAR_UID: NamedDef = NamedDef::name("PidNameCalendarUid", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:uid", pt::UNICODE);
pub const NAME_CALENDAR_VERSION: NamedDef = NamedDef::name("PidNameCalendarVersion", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:version", pt::UNICODE);
pub const NAME_CATEGORY: NamedDef = NamedDef::name("PidNameCategory", set::PS_PUBLIC_STRINGS, "Category", pt::UNICODE);
pub const NAME_CHARACTER_COUNT: NamedDef = NamedDef::name("PidNameCharacterCount", set::PS_PUBLIC_STRINGS, "CharCount", pt::LONG);
pub const NAME_COMMENTS: NamedDef = NamedDef::name("PidNameComments", set::PS_PUBLIC_STRINGS, "Comments", pt::UNICODE);
pub const NAME_COMPANY: NamedDef = NamedDef::name("PidNameCompany", set::PS_PUBLIC_STRINGS, "Company", pt::UNICODE);
pub const NAME_CONTENT_BASE: NamedDef = NamedDef::name("PidNameContentBase", set::PS_INTERNET_HEADERS, "Content-Base", pt::UNICODE);
pub const NAME_CONTENT_CLASS: NamedDef = NamedDef::name("PidNameContentClass", set::PS_INTERNET_HEADERS, "Content-Class", pt::UNICODE);
pub const NAME_CONTENT_TYPE: NamedDef = NamedDef::name("PidNameContentType", set::PS_INTERNET_HEADERS, "Content-Type", pt::UNICODE);
pub const NAME_CREATE_DATE_TIME_READ_ONLY: NamedDef = NamedDef::name("PidNameCreateDateTimeReadOnly", set::PS_PUBLIC_STRINGS, "CreateDtmRo", pt::SYSTIME);
pub const NAME_CROSS_REFERENCE: NamedDef = NamedDef::name("PidNameCrossReference", set::PS_INTERNET_HEADERS, "Xref", pt::UNICODE);
pub const NAME_DAV_ID: NamedDef = NamedDef::name("PidNameDavId", set::PS_PUBLIC_STRINGS, "DAV:id", pt::UNICODE);
pub const NAME_DAV_IS_COLLECTION: NamedDef = NamedDef::name("PidNameDavIsCollection", set::PS_PUBLIC_STRINGS, "DAV:iscollection", pt::BOOLEAN);
pub const NAME_DAV_IS_STRUCTURED_DOCUMENT: NamedDef = NamedDef::name("PidNameDavIsStructuredDocument", set::PS_PUBLIC_STRINGS, "DAV:isstructureddocument", pt::BOOLEAN);
pub const NAME_DAV_PARENT_NAME: NamedDef = NamedDef::name("PidNameDavParentName", set::PS_PUBLIC_STRINGS, "DAV:parentname", pt::UNICODE);
pub const NAME_DAV_UID: NamedDef = NamedDef::name("PidNameDavUid", set::PS_PUBLIC_STRINGS, "DAV:uid", pt::UNICODE);
pub const NAME_DOCUMENT_PARTS: NamedDef = NamedDef::name("PidNameDocumentParts", set::PS_PUBLIC_STRINGS, "DocParts", pt::UNICODE | pt::MV);
pub const NAME_EDIT_TIME: NamedDef = NamedDef::name("PidNameEditTime", set::PS_PUBLIC_STRINGS, "EditTime", pt::UNICODE);
pub const NAME_EXCHANGE_INTENDED_BUSY_STATUS: NamedDef = NamedDef::name("PidNameExchangeIntendedBusyStatus", set::PS_PUBLIC_STRINGS, "http://schemas.microsoft.com/exchange/intendedbusystatus", pt::UNICODE);
pub const NAME_EXCHANGE_JUNK_EMAIL_MOVE_STAMP: NamedDef = NamedDef::name("PidNameExchangeJunkEmailMoveStamp", set::PS_PUBLIC_STRINGS, "http://schemas.microsoft.com/exchange/junkemailmovestamp", pt::LONG);
pub const NAME_EXCHANGE_MODIFY_EXCEPTION_STRUCTURE: NamedDef = NamedDef::name("PidNameExchangeModifyExceptionStructure", set::PS_PUBLIC_STRINGS, "http://schemas.microsoft.com/exchange/modifyexceptionstruct", pt::BINARY);
pub const NAME_EXCHANGE_NO_MODIFY_EXCEPTIONS: NamedDef = NamedDef::name("PidNameExchangeNoModifyExceptions", set::PS_PUBLIC_STRINGS, "http://schemas.microsoft.com/exchange/nomodifyexceptions", pt::BOOLEAN);
pub const NAME_EXCHANGE_PATTERN_END: NamedDef = NamedDef::name("PidNameExchangePatternEnd", set::PS_PUBLIC_STRINGS, "http://schemas.microsoft.com/exchange/patternend", pt::SYSTIME);
pub const NAME_EXCHANGE_PATTERN_START: NamedDef = NamedDef::name("PidNameExchangePatternStart", set::PS_PUBLIC_STRINGS, "http://schemas.microsoft.com/exchange/patternstart", pt::SYSTIME);
pub const NAME_EXCHANGE_REMINDER_INTERVAL: NamedDef = NamedDef::name("PidNameExchangeReminderInterval", set::PS_PUBLIC_STRINGS, "http://schemas.microsoft.com/exchange/reminderinterval", pt::LONG);
pub const NAME_EXCH_DATABASE_SCHEMA: NamedDef = NamedDef::name("PidNameExchDatabaseSchema", set::PS_PUBLIC_STRINGS, "urn:schemas-microsoft-com:exch-data:baseschema", pt::UNICODE | pt::MV);
pub const NAME_EXCH_DATA_EXPECTED_CONTENT_CLASS: NamedDef = NamedDef::name("PidNameExchDataExpectedContentClass", set::PS_PUBLIC_STRINGS, "urn:schemas-microsoft-com:exch-data:expected-content-class", pt::UNICODE | pt::MV);
pub const NAME_EXCH_DATA_SCHEMA_COLLECTION_REFERENCE: NamedDef = NamedDef::name("PidNameExchDataSchemaCollectionReference", set::PS_PUBLIC_STRINGS, "urn:schemas-microsoft-com:exch-data:schema-collection-ref", pt::UNICODE);
pub const NAME_EXTRACTED_ADDRESSES: NamedDef = NamedDef::name("PidNameExtractedAddresses", set::PSETID_XMLEXTRACTEDENTITIES, "XmlExtractedAddresses", pt::UNICODE);
pub const NAME_EXTRACTED_CONTACTS: NamedDef = NamedDef::name("PidNameExtractedContacts", set::PSETID_XMLEXTRACTEDENTITIES, "XmlExtractedContacts", pt::UNICODE);
pub const NAME_EXTRACTED_EMAILS: NamedDef = NamedDef::name("PidNameExtractedEmails", set::PSETID_XMLEXTRACTEDENTITIES, "XmlExtractedEmails", pt::UNICODE);
pub const NAME_EXTRACTED_MEETINGS: NamedDef = NamedDef::name("PidNameExtractedMeetings", set::PSETID_XMLEXTRACTEDENTITIES, "XmlExtractedMeetings", pt::UNICODE);
pub const NAME_EXTRACTED_PHONES: NamedDef = NamedDef::name("PidNameExtractedPhones", set::PSETID_XMLEXTRACTEDENTITIES, "XmlExtractedPhones", pt::UNICODE);
pub const NAME_EXTRACTED_TASKS: NamedDef = NamedDef::name("PidNameExtractedTasks", set::PSETID_XMLEXTRACTEDENTITIES, "XmlExtractedTasks", pt::UNICODE);
pub const NAME_EXTRACTED_URLS: NamedDef = NamedDef::name("PidNameExtractedUrls", set::PSETID_XMLEXTRACTEDENTITIES, "XmlExtractedUrls", pt::UNICODE);
pub const NAME_FROM: NamedDef = NamedDef::name("PidNameFrom", set::PS_INTERNET_HEADERS, "From", pt::UNICODE);
pub const NAME_HEADING_PAIRS: NamedDef = NamedDef::name("PidNameHeadingPairs", set::PS_PUBLIC_STRINGS, "HeadingPairs", pt::BINARY);
pub const NAME_HIDDEN_COUNT: NamedDef = NamedDef::name("PidNameHiddenCount", set::PS_PUBLIC_STRINGS, "HiddenCount", pt::LONG);
pub const NAME_HTTPMAIL_CALENDAR: NamedDef = NamedDef::name("PidNameHttpmailCalendar", set::PS_PUBLIC_STRINGS, "urn:schemas:httpmail:calendar", pt::UNICODE);
pub const NAME_HTTPMAIL_HTML_DESCRIPTION: NamedDef = NamedDef::name("PidNameHttpmailHtmlDescription", set::PS_PUBLIC_STRINGS, "urn:schemas:httpmail:htmldescription", pt::UNICODE);
pub const NAME_HTTPMAIL_SEND_MESSAGE: NamedDef = NamedDef::name("PidNameHttpmailSendMessage", set::PS_PUBLIC_STRINGS, "urn:schemas:httpmail:sendmsg", pt::UNICODE);
pub const NAME_I_CALENDAR_RECURRENCE_DATE: NamedDef = NamedDef::name("PidNameICalendarRecurrenceDate", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:rdate", pt::SYSTIME | pt::MV);
pub const NAME_I_CALENDAR_RECURRENCE_RULE: NamedDef = NamedDef::name("PidNameICalendarRecurrenceRule", set::PS_PUBLIC_STRINGS, "urn:schemas:calendar:rrule", pt::UNICODE | pt::MV);
pub const NAME_INTERNET_SUBJECT: NamedDef = NamedDef::name("PidNameInternetSubject", set::PS_INTERNET_HEADERS, "Subject", pt::UNICODE);
pub const NAME_KEYWORDS: NamedDef = NamedDef::name("PidNameKeywords", set::PS_PUBLIC_STRINGS, "Keywords", pt::UNICODE | pt::MV);
pub const NAME_LAST_AUTHOR: NamedDef = NamedDef::name("PidNameLastAuthor", set::PS_PUBLIC_STRINGS, "LastAuthor", pt::UNICODE);
pub const NAME_LAST_PRINTED: NamedDef = NamedDef::name("PidNameLastPrinted", set::PS_PUBLIC_STRINGS, "LastPrinted", pt::SYSTIME);
pub const NAME_LAST_SAVE_DATE_TIME: NamedDef = NamedDef::name("PidNameLastSaveDateTime", set::PS_PUBLIC_STRINGS, "LastSaveDtm", pt::SYSTIME);
pub const NAME_LINE_COUNT: NamedDef = NamedDef::name("PidNameLineCount", set::PS_PUBLIC_STRINGS, "LineCount", pt::LONG);
pub const NAME_LINKS_DIRTY: NamedDef = NamedDef::name("PidNameLinksDirty", set::PS_PUBLIC_STRINGS, "LinksDirty", pt::BOOLEAN);
pub const NAME_MANAGER: NamedDef = NamedDef::name("PidNameManager", set::PS_PUBLIC_STRINGS, "Manager", pt::UNICODE);
pub const NAME_MEETING_DO_NOT_FORWARD: NamedDef = NamedDef::name("PidNameMeetingDoNotForward", set::PS_PUBLIC_STRINGS, "DoNotForward", pt::BOOLEAN);
pub const NAME_MSIP_LABELS: NamedDef = NamedDef::name("PidNameMSIPLabels", set::PS_INTERNET_HEADERS, "msip_labels", pt::UNICODE);
pub const NAME_MULTIMEDIA_CLIP_COUNT: NamedDef = NamedDef::name("PidNameMultimediaClipCount", set::PS_PUBLIC_STRINGS, "MMClipCount", pt::LONG);
pub const NAME_NOTE_COUNT: NamedDef = NamedDef::name("PidNameNoteCount", set::PS_PUBLIC_STRINGS, "NoteCount", pt::LONG);
pub const NAME_OMS_ACCOUNT_GUID: NamedDef = NamedDef::name("PidNameOMSAccountGuid", set::PS_PUBLIC_STRINGS, "OMSAccountGuid", pt::UNICODE);
pub const NAME_OMS_MOBILE_MODEL: NamedDef = NamedDef::name("PidNameOMSMobileModel", set::PS_PUBLIC_STRINGS, "OMSMobileModel", pt::UNICODE);
pub const NAME_OMS_SCHEDULE_TIME: NamedDef = NamedDef::name("PidNameOMSScheduleTime", set::PS_PUBLIC_STRINGS, "OMSScheduleTime", pt::SYSTIME);
pub const NAME_OMS_SERVICE_TYPE: NamedDef = NamedDef::name("PidNameOMSServiceType", set::PS_PUBLIC_STRINGS, "OMSServiceType", pt::LONG);
pub const NAME_OMS_SOURCE_TYPE: NamedDef = NamedDef::name("PidNameOMSSourceType", set::PS_PUBLIC_STRINGS, "OMSSourceType", pt::LONG);
pub const NAME_PAGE_COUNT: NamedDef = NamedDef::name("PidNamePageCount", set::PS_PUBLIC_STRINGS, "PageCount", pt::LONG);
pub const NAME_PARAGRAPH_COUNT: NamedDef = NamedDef::name("PidNameParagraphCount", set::PS_PUBLIC_STRINGS, "ParCount", pt::LONG);
pub const NAME_PHISHING_STAMP: NamedDef = NamedDef::name("PidNamePhishingStamp", set::PS_PUBLIC_STRINGS, "http://schemas.microsoft.com/outlook/phishingstamp", pt::LONG);
pub const NAME_PRESENTATION_FORMAT: NamedDef = NamedDef::name("PidNamePresentationFormat", set::PS_PUBLIC_STRINGS, "PresFormat", pt::UNICODE);
pub const NAME_QUARANTINE_ORIGINAL_SENDER: NamedDef = NamedDef::name("PidNameQuarantineOriginalSender", set::PS_PUBLIC_STRINGS, "quarantine-original-sender", pt::UNICODE);
pub const NAME_REVISION_NUMBER: NamedDef = NamedDef::name("PidNameRevisionNumber", set::PS_PUBLIC_STRINGS, "RevNumber", pt::UNICODE);
pub const NAME_RIGHTS_MANAGEMENT_LICENSE: NamedDef = NamedDef::name("PidNameRightsManagementLicense", set::PS_PUBLIC_STRINGS, "DRMLicense", pt::BINARY | pt::MV);
pub const NAME_SCALE: NamedDef = NamedDef::name("PidNameScale", set::PS_PUBLIC_STRINGS, "Scale", pt::BOOLEAN);
pub const NAME_SECURITY: NamedDef = NamedDef::name("PidNameSecurity", set::PS_PUBLIC_STRINGS, "Security", pt::LONG);
pub const NAME_SLIDE_COUNT: NamedDef = NamedDef::name("PidNameSlideCount", set::PS_PUBLIC_STRINGS, "SlideCount", pt::LONG);
pub const NAME_SUBJECT: NamedDef = NamedDef::name("PidNameSubject", set::PS_PUBLIC_STRINGS, "Subject", pt::UNICODE);
pub const NAME_TEMPLATE: NamedDef = NamedDef::name("PidNameTemplate", set::PS_PUBLIC_STRINGS, "Template", pt::UNICODE);
pub const NAME_THUMBNAIL: NamedDef = NamedDef::name("PidNameThumbnail", set::PS_PUBLIC_STRINGS, "Thumbnail", pt::BINARY);
pub const NAME_TITLE: NamedDef = NamedDef::name("PidNameTitle", set::PS_PUBLIC_STRINGS, "Title", pt::UNICODE);
pub const NAME_WORD_COUNT: NamedDef = NamedDef::name("PidNameWordCount", set::PS_PUBLIC_STRINGS, "WordCount", pt::LONG);
pub const NAME_X_CALL_ID: NamedDef = NamedDef::name("PidNameXCallId", set::PS_INTERNET_HEADERS, "X-CallID", pt::UNICODE);
pub const NAME_X_FAX_NUMBER_OF_PAGES: NamedDef = NamedDef::name("PidNameXFaxNumberOfPages", set::PS_INTERNET_HEADERS, "X-FaxNumberOfPages", pt::I2);
pub const NAME_X_REQUIRE_PROTECTED_PLAY_ON_PHONE: NamedDef = NamedDef::name("PidNameXRequireProtectedPlayOnPhone", set::PS_INTERNET_HEADERS, "X-RequireProtectedPlayOnPhone", pt::BOOLEAN);
pub const NAME_X_SENDER_TELEPHONE_NUMBER: NamedDef = NamedDef::name("PidNameXSenderTelephoneNumber", set::PS_INTERNET_HEADERS, "X-CallingTelephoneNumber", pt::UNICODE);
pub const NAME_X_SHARING_BROWSE_URL: NamedDef = NamedDef::name("PidNameXSharingBrowseUrl", set::PS_INTERNET_HEADERS, "X-Sharing-Browse-Url", pt::UNICODE);
pub const NAME_X_SHARING_CAPABILITIES: NamedDef = NamedDef::name("PidNameXSharingCapabilities", set::PS_INTERNET_HEADERS, "X-Sharing-Capabilities", pt::UNICODE);
pub const NAME_X_SHARING_CONFIG_URL: NamedDef = NamedDef::name("PidNameXSharingConfigUrl", set::PS_INTERNET_HEADERS, "X-Sharing-Config-Url", pt::UNICODE);
pub const NAME_X_SHARING_EXENDED_CAPS: NamedDef = NamedDef::name("PidNameXSharingExendedCaps", set::PS_INTERNET_HEADERS, "X-Sharing-Exended-Caps", pt::UNICODE);
pub const NAME_X_SHARING_FLAVOR: NamedDef = NamedDef::name("PidNameXSharingFlavor", set::PS_INTERNET_HEADERS, "X-Sharing-Flavor", pt::UNICODE);
pub const NAME_X_SHARING_INSTANCE_GUID: NamedDef = NamedDef::name("PidNameXSharingInstanceGuid", set::PS_INTERNET_HEADERS, "X-Sharing-Instance-Guid", pt::UNICODE);
pub const NAME_X_SHARING_LOCAL_TYPE: NamedDef = NamedDef::name("PidNameXSharingLocalType", set::PS_INTERNET_HEADERS, "X-Sharing-Local-Type", pt::UNICODE);
pub const NAME_X_SHARING_PROVIDER_GUID: NamedDef = NamedDef::name("PidNameXSharingProviderGuid", set::PS_INTERNET_HEADERS, "X-Sharing-Provider-Guid", pt::UNICODE);
pub const NAME_X_SHARING_PROVIDER_NAME: NamedDef = NamedDef::name("PidNameXSharingProviderName", set::PS_INTERNET_HEADERS, "X-Sharing-Provider-Name", pt::UNICODE);
pub const NAME_X_SHARING_PROVIDER_URL: NamedDef = NamedDef::name("PidNameXSharingProviderUrl", set::PS_INTERNET_HEADERS, "X-Sharing-Provider-Url", pt::UNICODE);
pub const NAME_X_SHARING_REMOTE_NAME: NamedDef = NamedDef::name("PidNameXSharingRemoteName", set::PS_INTERNET_HEADERS, "X-Sharing-Remote-Name", pt::UNICODE);
pub const NAME_X_SHARING_REMOTE_PATH: NamedDef = NamedDef::name("PidNameXSharingRemotePath", set::PS_INTERNET_HEADERS, "X-Sharing-Remote-Path", pt::UNICODE);
pub const NAME_X_SHARING_REMOTE_STORE_UID: NamedDef = NamedDef::name("PidNameXSharingRemoteStoreUid", set::PS_INTERNET_HEADERS, "X-Sharing-Remote-Store-Uid", pt::UNICODE);
pub const NAME_X_SHARING_REMOTE_TYPE: NamedDef = NamedDef::name("PidNameXSharingRemoteType", set::PS_INTERNET_HEADERS, "X-Sharing-Remote-Type", pt::UNICODE);
pub const NAME_X_SHARING_REMOTE_UID: NamedDef = NamedDef::name("PidNameXSharingRemoteUid", set::PS_INTERNET_HEADERS, "X-Sharing-Remote-Uid", pt::UNICODE);
pub const NAME_X_VOICE_MESSAGE_ATTACHMENT_ORDER: NamedDef = NamedDef::name("PidNameXVoiceMessageAttachmentOrder", set::PS_INTERNET_HEADERS, "X-AttachmentOrder", pt::UNICODE);
pub const NAME_X_VOICE_MESSAGE_DURATION: NamedDef = NamedDef::name("PidNameXVoiceMessageDuration", set::PS_INTERNET_HEADERS, "X-VoiceMessageDuration", pt::I2);
pub const NAME_X_VOICE_MESSAGE_SENDER_NAME: NamedDef = NamedDef::name("PidNameXVoiceMessageSenderName", set::PS_INTERNET_HEADERS, "X-VoiceMessageSenderName", pt::UNICODE);

/// Every definition, in seed order.
pub const ALL: &[NamedDef] = &[
    LID_ADDRESS_BOOK_PROVIDER_ARRAY_TYPE,
    LID_ADDRESS_BOOK_PROVIDER_EMAIL_LIST,
    LID_ADDRESS_COUNTRY_CODE,
    LID_AGING_DONT_AGE_ME,
    LID_ALL_ATTENDEES_STRING,
    LID_ALLOW_EXTERNAL_CHECK,
    LID_ANNIVERSARY_EVENT_ENTRY_ID,
    LID_APPOINTMENT_AUXILIARY_FLAGS,
    LID_APPOINTMENT_COLOR,
    LID_APPOINTMENT_COUNTER_PROPOSAL,
    LID_APPOINTMENT_DURATION,
    LID_APPOINTMENT_END_DATE,
    LID_APPOINTMENT_END_TIME,
    LID_APPOINTMENT_END_WHOLE,
    LID_APPOINTMENT_LAST_SEQUENCE,
    LID_APPOINTMENT_MESSAGE_CLASS,
    LID_APPOINTMENT_NOT_ALLOW_PROPOSE,
    LID_APPOINTMENT_PROPOSAL_NUMBER,
    LID_APPOINTMENT_PROPOSED_DURATION,
    LID_APPOINTMENT_PROPOSED_END_WHOLE,
    LID_APPOINTMENT_PROPOSED_START_WHOLE,
    LID_APPOINTMENT_RECUR,
    LID_APPOINTMENT_REPLY_NAME,
    LID_APPOINTMENT_REPLY_TIME,
    LID_APPOINTMENT_SEQUENCE,
    LID_APPOINTMENT_SEQUENCE_TIME,
    LID_APPOINTMENT_START_DATE,
    LID_APPOINTMENT_START_TIME,
    LID_APPOINTMENT_START_WHOLE,
    LID_APPOINTMENT_STATE_FLAGS,
    LID_APPOINTMENT_SUB_TYPE,
    LID_APPOINTMENT_TIME_ZONE_DEFINITION_END_DISPLAY,
    LID_APPOINTMENT_TIME_ZONE_DEFINITION_RECUR,
    LID_APPOINTMENT_TIME_ZONE_DEFINITION_START_DISPLAY,
    LID_APPOINTMENT_UNSENDABLE_RECIPIENTS,
    LID_APPOINTMENT_UPDATE_TIME,
    LID_ATTENDEE_CRITICAL_CHANGE,
    LID_AUTO_FILL_LOCATION,
    LID_AUTO_LOG,
    LID_AUTO_PROCESS_STATE,
    LID_AUTO_START_CHECK,
    LID_BILLING,
    LID_BIRTHDAY_EVENT_ENTRY_ID,
    LID_BIRTHDAY_LOCAL,
    LID_BUSINESS_CARD_CARD_PICTURE,
    LID_BUSINESS_CARD_DISPLAY_DEFINITION,
    LID_BUSY_STATUS,
    LID_CALENDAR_TYPE,
    LID_CATEGORIES,
    LID_CC_ATTENDEES_STRING,
    LID_CHANGE_HIGHLIGHT,
    LID_CLASSIFICATION,
    LID_CLASSIFICATION_DESCRIPTION,
    LID_CLASSIFICATION_GUID,
    LID_CLASSIFICATION_KEEP,
    LID_CLASSIFIED,
    LID_CLEAN_GLOBAL_OBJECT_ID,
    LID_CLIENT_INTENT,
    LID_CLIP_END,
    LID_CLIP_START,
    LID_COLLABORATE_DOC,
    LID_COMMON_END,
    LID_COMMON_START,
    LID_COMPANIES,
    LID_CONFERENCING_CHECK,
    LID_CONFERENCING_TYPE,
    LID_CONTACT_CHARACTER_SET,
    LID_CONTACT_ITEM_DATA,
    LID_CONTACT_LINKED_GLOBAL_ADDRESS_LIST_ENTRY_ID,
    LID_CONTACT_LINK_ENTRY,
    LID_CONTACT_LINK_GLOBAL_ADDRESS_LIST_LINK_ID,
    LID_CONTACT_LINK_GLOBAL_ADDRESS_LIST_LINK_STATE,
    LID_CONTACT_LINK_LINK_REJECT_HISTORY,
    LID_CONTACT_LINK_NAME,
    LID_CONTACT_LINK_SEARCH_KEY,
    LID_CONTACT_LINK_SMTP_ADDRESS_CACHE,
    LID_CONTACTS,
    LID_CONTACT_USER_FIELD1,
    LID_CONTACT_USER_FIELD2,
    LID_CONTACT_USER_FIELD3,
    LID_CONTACT_USER_FIELD4,
    LID_CONVERSATION_ACTION_LAST_APPLIED_TIME,
    LID_CONVERSATION_ACTION_MAX_DELIVERY_TIME,
    LID_CONVERSATION_ACTION_MOVE_FOLDER_EID,
    LID_CONVERSATION_ACTION_MOVE_STORE_EID,
    LID_CONVERSATION_ACTION_VERSION,
    LID_CONVERSATION_PROCESSED,
    LID_CURRENT_VERSION,
    LID_CURRENT_VERSION_NAME,
    LID_DAY_INTERVAL,
    LID_DAY_OF_MONTH,
    LID_DELEGATE_MAIL,
    LID_DEPARTMENT,
    LID_DIRECTORY,
    LID_DISTRIBUTION_LIST_CHECKSUM,
    LID_DISTRIBUTION_LIST_MEMBERS,
    LID_DISTRIBUTION_LIST_NAME,
    LID_DISTRIBUTION_LIST_ONE_OFF_MEMBERS,
    LID_DISTRIBUTION_LIST_STREAM,
    LID_EMAIL1_ADDRESS_TYPE,
    LID_EMAIL1_DISPLAY_NAME,
    LID_EMAIL1_EMAIL_ADDRESS,
    LID_EMAIL1_ORIGINAL_DISPLAY_NAME,
    LID_EMAIL1_ORIGINAL_ENTRY_ID,
    LID_EMAIL2_ADDRESS_TYPE,
    LID_EMAIL2_DISPLAY_NAME,
    LID_EMAIL2_EMAIL_ADDRESS,
    LID_EMAIL2_ORIGINAL_DISPLAY_NAME,
    LID_EMAIL2_ORIGINAL_ENTRY_ID,
    LID_EMAIL3_ADDRESS_TYPE,
    LID_EMAIL3_DISPLAY_NAME,
    LID_EMAIL3_EMAIL_ADDRESS,
    LID_EMAIL3_ORIGINAL_DISPLAY_NAME,
    LID_EMAIL3_ORIGINAL_ENTRY_ID,
    LID_END_RECURRENCE_DATE,
    LID_END_RECURRENCE_TIME,
    LID_EXCEPTION_REPLACE_TIME,
    LID_FAX1_ADDRESS_TYPE,
    LID_FAX1_EMAIL_ADDRESS,
    LID_FAX1_ORIGINAL_DISPLAY_NAME,
    LID_FAX1_ORIGINAL_ENTRY_ID,
    LID_FAX2_ADDRESS_TYPE,
    LID_FAX2_EMAIL_ADDRESS,
    LID_FAX2_ORIGINAL_DISPLAY_NAME,
    LID_FAX2_ORIGINAL_ENTRY_ID,
    LID_FAX3_ADDRESS_TYPE,
    LID_FAX3_EMAIL_ADDRESS,
    LID_FAX3_ORIGINAL_DISPLAY_NAME,
    LID_FAX3_ORIGINAL_ENTRY_ID,
    LID_F_EXCEPTIONAL_ATTENDEES,
    LID_F_EXCEPTIONAL_BODY,
    LID_FILE_UNDER,
    LID_FILE_UNDER_ID,
    LID_FILE_UNDER_LIST,
    LID_F_INVITED,
    LID_FLAG_REQUEST,
    LID_FLAG_STRING,
    LID_FORWARD_INSTANCE,
    LID_FORWARD_NOTIFICATION_RECIPIENTS,
    LID_F_OTHERS_APPOINTMENT,
    LID_FREE_BUSY_LOCATION,
    LID_GLOBAL_OBJECT_ID,
    LID_HAS_PICTURE,
    LID_HOME_ADDRESS,
    LID_HOME_ADDRESS_COUNTRY_CODE,
    LID_HTML,
    LID_I_CALENDAR_DAY_OF_WEEK_MASK,
    LID_INBOUND_I_CAL_STREAM,
    LID_INFO_PATH_FORM_NAME,
    LID_INSTANT_MESSAGING_ADDRESS,
    LID_INTENDED_BUSY_STATUS,
    LID_INTERNET_ACCOUNT_NAME,
    LID_INTERNET_ACCOUNT_STAMP,
    LID_IS_CONTACT_LINKED,
    LID_IS_EXCEPTION,
    LID_IS_RECURRING,
    LID_IS_SILENT,
    LID_LINKED_TASK_ITEMS,
    LID_LOCATION,
    LID_LOG_DOCUMENT_POSTED,
    LID_LOG_DOCUMENT_PRINTED,
    LID_LOG_DOCUMENT_ROUTED,
    LID_LOG_DOCUMENT_SAVED,
    LID_LOG_DURATION,
    LID_LOG_END,
    LID_LOG_FLAGS,
    LID_LOG_START,
    LID_LOG_TYPE,
    LID_LOG_TYPE_DESC,
    LID_MEETING_TYPE,
    LID_MEETING_WORKSPACE_URL,
    LID_MONTH_INTERVAL,
    LID_MONTH_OF_YEAR,
    LID_MONTH_OF_YEAR_MASK,
    LID_NET_SHOW_URL,
    LID_NO_END_DATE_FLAG,
    LID_NON_SENDABLE_BCC,
    LID_NON_SENDABLE_CC,
    LID_NON_SENDABLE_TO,
    LID_NON_SEND_BCC_TRACK_STATUS,
    LID_NON_SEND_CC_TRACK_STATUS,
    LID_NON_SEND_TO_TRACK_STATUS,
    LID_NOTE_COLOR,
    LID_NOTE_HEIGHT,
    LID_NOTE_WIDTH,
    LID_NOTE_X,
    LID_NOTE_Y,
    LID_OCCURRENCES,
    LID_OLD_LOCATION,
    LID_OLD_RECURRENCE_TYPE,
    LID_OLD_WHEN_END_WHOLE,
    LID_OLD_WHEN_START_WHOLE,
    LID_ONLINE_PASSWORD,
    LID_OPTIONAL_ATTENDEES,
    LID_ORGANIZER_ALIAS,
    LID_ORIGINAL_STORE_ENTRY_ID,
    LID_OTHER_ADDRESS,
    LID_OTHER_ADDRESS_COUNTRY_CODE,
    LID_OWNER_CRITICAL_CHANGE,
    LID_OWNER_NAME,
    LID_PENDING_STATE_FOR_SITE_MAILBOX_DOCUMENT,
    LID_PERCENT_COMPLETE,
    LID_POSTAL_ADDRESS_ID,
    LID_POST_RSS_CHANNEL,
    LID_POST_RSS_CHANNEL_LINK,
    LID_POST_RSS_ITEM_GUID,
    LID_POST_RSS_ITEM_HASH,
    LID_POST_RSS_ITEM_LINK,
    LID_POST_RSS_ITEM_XML,
    LID_POST_RSS_SUBSCRIPTION,
    LID_PRIVATE,
    LID_PROMPT_SEND_UPDATE,
    LID_RECURRENCE_DURATION,
    LID_RECURRENCE_PATTERN,
    LID_RECURRENCE_TYPE,
    LID_RECURRING,
    LID_REFERENCE_ENTRY_ID,
    LID_REMINDER_DELTA,
    LID_REMINDER_FILE_PARAMETER,
    LID_REMINDER_OVERRIDE,
    LID_REMINDER_PLAY_SOUND,
    LID_REMINDER_SET,
    LID_REMINDER_SIGNAL_TIME,
    LID_REMINDER_TIME,
    LID_REMINDER_TIME_DATE,
    LID_REMINDER_TIME_TIME,
    LID_REMINDER_TYPE,
    LID_REMOTE_STATUS,
    LID_REQUIRED_ATTENDEES,
    LID_RESOURCE_ATTENDEES,
    LID_RESPONSE_STATUS,
    LID_SERVER_PROCESSED,
    LID_SERVER_PROCESSING_ACTIONS,
    LID_SHARING_ANONYMITY,
    LID_SHARING_BINDING_ENTRY_ID,
    LID_SHARING_BROWSE_URL,
    LID_SHARING_CAPABILITIES,
    LID_SHARING_CONFIGURATION_URL,
    LID_SHARING_DATA_RANGE_END,
    LID_SHARING_DATA_RANGE_START,
    LID_SHARING_DETAIL,
    LID_SHARING_EXTENSION_XML,
    LID_SHARING_FILTER,
    LID_SHARING_FLAGS,
    LID_SHARING_FLAVOR,
    LID_SHARING_FOLDER_ENTRY_ID,
    LID_SHARING_INDEX_ENTRY_ID,
    LID_SHARING_INITIATOR_ENTRY_ID,
    LID_SHARING_INITIATOR_NAME,
    LID_SHARING_INITIATOR_SMTP,
    LID_SHARING_INSTANCE_GUID,
    LID_SHARING_LAST_AUTO_SYNC_TIME,
    LID_SHARING_LAST_SYNC_TIME,
    LID_SHARING_LOCAL_COMMENT,
    LID_SHARING_LOCAL_LAST_MODIFICATION_TIME,
    LID_SHARING_LOCAL_NAME,
    LID_SHARING_LOCAL_PATH,
    LID_SHARING_LOCAL_STORE_UID,
    LID_SHARING_LOCAL_TYPE,
    LID_SHARING_LOCAL_UID,
    LID_SHARING_ORIGINAL_MESSAGE_ENTRY_ID,
    LID_SHARING_PARENT_BINDING_ENTRY_ID,
    LID_SHARING_PARTICIPANTS,
    LID_SHARING_PERMISSIONS,
    LID_SHARING_PROVIDER_EXTENSION,
    LID_SHARING_PROVIDER_GUID,
    LID_SHARING_PROVIDER_NAME,
    LID_SHARING_PROVIDER_URL,
    LID_SHARING_RANGE_END,
    LID_SHARING_RANGE_START,
    LID_SHARING_RECIPROCATION,
    LID_SHARING_REMOTE_BYTE_SIZE,
    LID_SHARING_REMOTE_COMMENT,
    LID_SHARING_REMOTE_CRC,
    LID_SHARING_REMOTE_LAST_MODIFICATION_TIME,
    LID_SHARING_REMOTE_MESSAGE_COUNT,
    LID_SHARING_REMOTE_NAME,
    LID_SHARING_REMOTE_PASS,
    LID_SHARING_REMOTE_PATH,
    LID_SHARING_REMOTE_STORE_UID,
    LID_SHARING_REMOTE_TYPE,
    LID_SHARING_REMOTE_UID,
    LID_SHARING_REMOTE_USER,
    LID_SHARING_REMOTE_VERSION,
    LID_SHARING_RESPONSE_TIME,
    LID_SHARING_RESPONSE_TYPE,
    LID_SHARING_ROAM_LOG,
    LID_SHARING_START,
    LID_SHARING_STATUS,
    LID_SHARING_STOP,
    LID_SHARING_SYNC_FLAGS,
    LID_SHARING_SYNC_INTERVAL,
    LID_SHARING_TIME_TO_LIVE,
    LID_SHARING_TIME_TO_LIVE_AUTO,
    LID_SHARING_WORKING_HOURS_DAYS,
    LID_SHARING_WORKING_HOURS_END,
    LID_SHARING_WORKING_HOURS_START,
    LID_SHARING_WORKING_HOURS_TIME_ZONE,
    LID_SIDE_EFFECTS,
    LID_SINGLE_BODY_I_CAL,
    LID_SMART_NO_ATTACH,
    LID_SPAM_ORIGINAL_FOLDER,
    LID_START_RECURRENCE_DATE,
    LID_START_RECURRENCE_TIME,
    LID_TASK_ACCEPTANCE_STATE,
    LID_TASK_ACCEPTED,
    LID_TASK_ACTUAL_EFFORT,
    LID_TASK_ASSIGNER,
    LID_TASK_ASSIGNERS,
    LID_TASK_COMPLETE,
    LID_TASK_CUSTOM_FLAGS,
    LID_TASK_DATE_COMPLETED,
    LID_TASK_DEAD_OCCURRENCE,
    LID_TASK_DUE_DATE,
    LID_TASK_ESTIMATED_EFFORT,
    LID_TASK_F_CREATOR,
    LID_TASK_F_FIX_OFFLINE,
    LID_TASK_F_RECURRING,
    LID_TASK_GLOBAL_ID,
    LID_TASK_HISTORY,
    LID_TASK_LAST_DELEGATE,
    LID_TASK_LAST_UPDATE,
    LID_TASK_LAST_USER,
    LID_TASK_MODE,
    LID_TASK_MULTIPLE_RECIPIENTS,
    LID_TASK_NO_COMPUTE,
    LID_TASK_ORDINAL,
    LID_TASK_OWNER,
    LID_TASK_OWNERSHIP,
    LID_TASK_RECURRENCE,
    LID_TASK_RESET_REMINDER,
    LID_TASK_ROLE,
    LID_TASK_START_DATE,
    LID_TASK_STATE,
    LID_TASK_STATUS,
    LID_TASK_STATUS_ON_COMPLETE,
    LID_TASK_UPDATES,
    LID_TASK_VERSION,
    LID_TEAM_TASK,
    LID_TIME_ZONE,
    LID_TIME_ZONE_DESCRIPTION,
    LID_TIME_ZONE_STRUCT,
    LID_TO_ATTENDEES_STRING,
    LID_TO_DO_ORDINAL_DATE,
    LID_TO_DO_SUB_ORDINAL,
    LID_TO_DO_TITLE,
    LID_USE_TNEF,
    LID_VALID_FLAG_STRING_PROOF,
    LID_VERB_RESPONSE,
    LID_VERB_STREAM,
    LID_WEDDING_ANNIVERSARY_LOCAL,
    LID_WEEK_INTERVAL,
    LID_WHERE,
    LID_WORK_ADDRESS,
    LID_WORK_ADDRESS_CITY,
    LID_WORK_ADDRESS_COUNTRY,
    LID_WORK_ADDRESS_COUNTRY_CODE,
    LID_WORK_ADDRESS_POSTAL_CODE,
    LID_WORK_ADDRESS_POST_OFFICE_BOX,
    LID_WORK_ADDRESS_STATE,
    LID_WORK_ADDRESS_STREET,
    LID_YEAR_INTERVAL,
    LID_YOMI_COMPANY_NAME,
    LID_YOMI_FIRST_NAME,
    LID_YOMI_LAST_NAME,
    NAME_ACCEPT_LANGUAGE,
    NAME_APPLICATION_NAME,
    NAME_ATTACHMENT_MAC_CONTENT_TYPE,
    NAME_ATTACHMENT_MAC_INFO,
    NAME_ATTACHMENT_ORIGINAL_PERMISSION_TYPE,
    NAME_ATTACHMENT_PERMISSION_TYPE,
    NAME_ATTACHMENT_PROVIDER_TYPE,
    NAME_AUDIO_NOTES,
    NAME_AUTHOR,
    NAME_AUTOMATIC_SPEECH_RECOGNITION_DATA,
    NAME_BYTE_COUNT,
    NAME_CALENDAR_ATTENDEE_ROLE,
    NAME_CALENDAR_BUSYSTATUS,
    NAME_CALENDAR_CONTACT,
    NAME_CALENDAR_CONTACT_URL,
    NAME_CALENDAR_CREATED,
    NAME_CALENDAR_DESCRIPTION_URL,
    NAME_CALENDAR_DURATION,
    NAME_CALENDAR_EXCEPTION_DATE,
    NAME_CALENDAR_EXCEPTION_RULE,
    NAME_CALENDAR_GEO_LATITUDE,
    NAME_CALENDAR_GEO_LONGITUDE,
    NAME_CALENDAR_INSTANCE_TYPE,
    NAME_CALENDAR_IS_ORGANIZER,
    NAME_CALENDAR_LAST_MODIFIED,
    NAME_CALENDAR_LOCATION_URL,
    NAME_CALENDAR_MEETING_STATUS,
    NAME_CALENDAR_METHOD,
    NAME_CALENDAR_PRODUCT_ID,
    NAME_CALENDAR_RECURRENCE_ID_RANGE,
    NAME_CALENDAR_REMINDER_OFFSET,
    NAME_CALENDAR_RESOURCES,
    NAME_CALENDAR_RSVP,
    NAME_CALENDAR_SEQUENCE,
    NAME_CALENDAR_TIME_ZONE,
    NAME_CALENDAR_TIME_ZONE_ID,
    NAME_CALENDAR_TRANSPARENT,
    NAME_CALENDAR_UID,
    NAME_CALENDAR_VERSION,
    NAME_CATEGORY,
    NAME_CHARACTER_COUNT,
    NAME_COMMENTS,
    NAME_COMPANY,
    NAME_CONTENT_BASE,
    NAME_CONTENT_CLASS,
    NAME_CONTENT_TYPE,
    NAME_CREATE_DATE_TIME_READ_ONLY,
    NAME_CROSS_REFERENCE,
    NAME_DAV_ID,
    NAME_DAV_IS_COLLECTION,
    NAME_DAV_IS_STRUCTURED_DOCUMENT,
    NAME_DAV_PARENT_NAME,
    NAME_DAV_UID,
    NAME_DOCUMENT_PARTS,
    NAME_EDIT_TIME,
    NAME_EXCHANGE_INTENDED_BUSY_STATUS,
    NAME_EXCHANGE_JUNK_EMAIL_MOVE_STAMP,
    NAME_EXCHANGE_MODIFY_EXCEPTION_STRUCTURE,
    NAME_EXCHANGE_NO_MODIFY_EXCEPTIONS,
    NAME_EXCHANGE_PATTERN_END,
    NAME_EXCHANGE_PATTERN_START,
    NAME_EXCHANGE_REMINDER_INTERVAL,
    NAME_EXCH_DATABASE_SCHEMA,
    NAME_EXCH_DATA_EXPECTED_CONTENT_CLASS,
    NAME_EXCH_DATA_SCHEMA_COLLECTION_REFERENCE,
    NAME_EXTRACTED_ADDRESSES,
    NAME_EXTRACTED_CONTACTS,
    NAME_EXTRACTED_EMAILS,
    NAME_EXTRACTED_MEETINGS,
    NAME_EXTRACTED_PHONES,
    NAME_EXTRACTED_TASKS,
    NAME_EXTRACTED_URLS,
    NAME_FROM,
    NAME_HEADING_PAIRS,
    NAME_HIDDEN_COUNT,
    NAME_HTTPMAIL_CALENDAR,
    NAME_HTTPMAIL_HTML_DESCRIPTION,
    NAME_HTTPMAIL_SEND_MESSAGE,
    NAME_I_CALENDAR_RECURRENCE_DATE,
    NAME_I_CALENDAR_RECURRENCE_RULE,
    NAME_INTERNET_SUBJECT,
    NAME_KEYWORDS,
    NAME_LAST_AUTHOR,
    NAME_LAST_PRINTED,
    NAME_LAST_SAVE_DATE_TIME,
    NAME_LINE_COUNT,
    NAME_LINKS_DIRTY,
    NAME_MANAGER,
    NAME_MEETING_DO_NOT_FORWARD,
    NAME_MSIP_LABELS,
    NAME_MULTIMEDIA_CLIP_COUNT,
    NAME_NOTE_COUNT,
    NAME_OMS_ACCOUNT_GUID,
    NAME_OMS_MOBILE_MODEL,
    NAME_OMS_SCHEDULE_TIME,
    NAME_OMS_SERVICE_TYPE,
    NAME_OMS_SOURCE_TYPE,
    NAME_PAGE_COUNT,
    NAME_PARAGRAPH_COUNT,
    NAME_PHISHING_STAMP,
    NAME_PRESENTATION_FORMAT,
    NAME_QUARANTINE_ORIGINAL_SENDER,
    NAME_REVISION_NUMBER,
    NAME_RIGHTS_MANAGEMENT_LICENSE,
    NAME_SCALE,
    NAME_SECURITY,
    NAME_SLIDE_COUNT,
    NAME_SUBJECT,
    NAME_TEMPLATE,
    NAME_THUMBNAIL,
    NAME_TITLE,
    NAME_WORD_COUNT,
    NAME_X_CALL_ID,
    NAME_X_FAX_NUMBER_OF_PAGES,
    NAME_X_REQUIRE_PROTECTED_PLAY_ON_PHONE,
    NAME_X_SENDER_TELEPHONE_NUMBER,
    NAME_X_SHARING_BROWSE_URL,
    NAME_X_SHARING_CAPABILITIES,
    NAME_X_SHARING_CONFIG_URL,
    NAME_X_SHARING_EXENDED_CAPS,
    NAME_X_SHARING_FLAVOR,
    NAME_X_SHARING_INSTANCE_GUID,
    NAME_X_SHARING_LOCAL_TYPE,
    NAME_X_SHARING_PROVIDER_GUID,
    NAME_X_SHARING_PROVIDER_NAME,
    NAME_X_SHARING_PROVIDER_URL,
    NAME_X_SHARING_REMOTE_NAME,
    NAME_X_SHARING_REMOTE_PATH,
    NAME_X_SHARING_REMOTE_STORE_UID,
    NAME_X_SHARING_REMOTE_TYPE,
    NAME_X_SHARING_REMOTE_UID,
    NAME_X_VOICE_MESSAGE_ATTACHMENT_ORDER,
    NAME_X_VOICE_MESSAGE_DURATION,
    NAME_X_VOICE_MESSAGE_SENDER_NAME,
];
