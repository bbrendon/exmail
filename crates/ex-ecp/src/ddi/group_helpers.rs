//! `DistributionGroupHelper` and `Office365GroupHelper` functions the group schemas call.

use super::value::V;

/// `DistributionGroupHelper.GetSupportedRecipientTypeDetails()`: `,GroupMailbox` is added only when `IsUserValidToSeeOffice365Groups` holds
/// (Azure AD; never on premises).
pub const SUPPORTED_RECIPIENT_TYPE_DETAILS: &str = "MailNonUniversalGroup,MailUniversalDistributionGroup,MailUniversalSecurityGroup,DynamicDistributionGroup";

pub fn supported_recipient_type_details_array() -> V {
    super::helpers::to_array_of_strings(&V::Str(SUPPORTED_RECIPIENT_TYPE_DETAILS.to_owned()))
}

/// `StringExtension.ToSuggestionFilterString(input, additionalFilter)`.
pub fn suggestion_filter_string(input: &V, additional: &str) -> V {
    let text = match input {
        V::Null => String::new(),
        v => v.to_text(),
    };
    if text.is_empty() {
        return V::Str(String::new());
    }
    let t = text.replace('\'', "''");
    let parts = [
        format!("Alias -like '{t}*'"),
        format!("DisplayName -like '{t}*'"),
        format!("Department -like '{t}*'"),
        format!("FirstName -like '{t}*'"),
        format!("LastName -like '{t}*'"),
        format!("EmailAddresses -like 'SMTP:{t}*'"),
        format!("ExternalEmailAddress -like 'SMTP:{t}*'"),
    ];
    V::Str(format!("({additional} -and ({}))", parts.join(" -or ")))
}

/// `Office365GroupHelper.IsGroupManageableByCurrentUser`: any group but a Microsoft 365 group (`GroupMailbox`) is; for that one the
/// executing user needs Azure AD rights, which an on-premises organization does not have.
pub fn is_group_manageable_by_current_user(recipient_type: &V) -> bool {
    recipient_type.to_text() != "GroupMailbox"
}

/// `LocDescription` of the `RecipientTypeDetails` enum values (`DirectoryStrings` ids, which are `EnumStrings` keys of the control panel):
/// `LocalizedDescriptionAttribute.FromEnum` of a `RecipientTypeDetails` value (`DDIUtil.EnumToLocalizedString`).
pub fn recipient_type_details_loc_key(name: &str) -> Option<&'static str> {
    Some(match name {
        "None" => "UndefinedRecipientTypeDetails",
        "UserMailbox" => "MailboxUserRecipientTypeDetails",
        "LinkedMailbox" => "LinkedMailboxRecipientTypeDetails",
        "SharedMailbox" => "SharedMailboxRecipientTypeDetails",
        "LegacyMailbox" => "LegacyMailboxRecipientTypeDetails",
        "RoomMailbox" => "ConferenceRoomMailboxRecipientTypeDetails",
        "EquipmentMailbox" => "EquipmentMailboxRecipientTypeDetails",
        "MailContact" => "MailEnabledContactRecipientTypeDetails",
        "MailUser" => "MailEnabledUserRecipientTypeDetails",
        "MailUniversalDistributionGroup" => "MailEnabledUniversalDistributionGroupRecipientTypeDetails",
        "MailNonUniversalGroup" => "MailEnabledNonUniversalGroupRecipientTypeDetails",
        "MailUniversalSecurityGroup" => "MailEnabledUniversalSecurityGroupRecipientTypeDetails",
        "DynamicDistributionGroup" => "MailEnabledDynamicDistributionGroupRecipientTypeDetails",
        "PublicFolder" => "PublicFolderRecipientTypeDetails",
        "SystemAttendantMailbox" => "SystemAttendantMailboxRecipientTypeDetails",
        "SystemMailbox" => "SystemMailboxRecipientTypeDetails",
        "MailForestContact" => "MailEnabledForestContactRecipientTypeDetails",
        "User" => "UserRecipientTypeDetails",
        "Contact" => "ContactRecipientTypeDetails",
        "UniversalDistributionGroup" => "UniversalDistributionGroupRecipientTypeDetails",
        "UniversalSecurityGroup" => "UniversalSecurityGroupRecipientTypeDetails",
        "NonUniversalGroup" => "NonUniversalGroupRecipientTypeDetails",
        "DisabledUser" => "DisabledUserRecipientTypeDetails",
        "MicrosoftExchange" => "MicrosoftExchangeRecipientTypeDetails",
        "ArbitrationMailbox" => "ArbitrationMailboxTypeDetails",
        "MailboxPlan" => "MailboxPlanTypeDetails",
        "LinkedUser" => "LinkedUserTypeDetails",
        "RoomList" => "RoomListGroupTypeDetails",
        "DiscoveryMailbox" => "DiscoveryMailboxTypeDetails",
        "RoleGroup" => "RoleGroupTypeDetails",
        "RemoteUserMailbox" => "RemoteUserMailboxTypeDetails",
        "Computer" => "ComputerRecipientTypeDetails",
        "RemoteRoomMailbox" => "RemoteRoomMailboxTypeDetails",
        "RemoteEquipmentMailbox" => "RemoteEquipmentMailboxTypeDetails",
        "RemoteSharedMailbox" => "RemoteSharedMailboxTypeDetails",
        "PublicFolderMailbox" => "PublicFolderMailboxRecipientTypeDetails",
        "TeamMailbox" => "TeamMailboxRecipientTypeDetails",
        "RemoteTeamMailbox" => "RemoteTeamMailboxRecipientTypeDetails",
        "MonitoringMailbox" => "MonitoringMailboxRecipientTypeDetails",
        "GroupMailbox" => "GroupMailboxRecipientTypeDetails",
        "LinkedRoomMailbox" => "LinkedRoomMailboxRecipientTypeDetails",
        "AuditLogMailbox" => "AuditLogMailboxRecipientTypeDetails",
        "RemoteGroupMailbox" => "RemoteGroupMailboxRecipientTypeDetails",
        "SchedulingMailbox" => "SchedulingMailboxRecipientTypeDetails",
        "GuestMailUser" => "GuestMailUserRecipientTypeDetails",
        "AuxAuditLogMailbox" => "AuxAuditLogMailboxRecipientTypeDetails",
        "SupervisoryReviewPolicyMailbox" => "SupervisoryReviewPolicyMailboxRecipientTypeDetails",
        _ => return None,
    })
}
