//! Recipient types and display types: what `Get-Recipient` shows as `RecipientType`, `RecipientTypeDetails`, and what
//! the address book shows as `PidTagDisplayType` / `PidTagDisplayTypeEx`.

use ex_store::AccountKind;

pub const RECIPIENT_TYPES: [&str; 18] = [
    "Invalid",
    "User",
    "UserMailbox",
    "MailUser",
    "Contact",
    "MailContact",
    "Group",
    "MailUniversalDistributionGroup",
    "MailUniversalSecurityGroup",
    "MailNonUniversalGroup",
    "DynamicDistributionGroup",
    "PublicFolder",
    "PublicDatabase",
    "SystemAttendantMailbox",
    "SystemMailbox",
    "MicrosoftExchange",
    "Computer",
    "None",
];

pub const DETAILS: [(&str, u64); 47] = [
    ("None", 0),
    ("UserMailbox", 1),
    ("LinkedMailbox", 2),
    ("SharedMailbox", 4),
    ("LegacyMailbox", 8),
    ("RoomMailbox", 0x10),
    ("EquipmentMailbox", 0x20),
    ("MailContact", 0x40),
    ("MailUser", 0x80),
    ("MailUniversalDistributionGroup", 0x100),
    ("MailNonUniversalGroup", 0x200),
    ("MailUniversalSecurityGroup", 0x400),
    ("DynamicDistributionGroup", 0x800),
    ("PublicFolder", 0x1000),
    ("SystemAttendantMailbox", 0x2000),
    ("SystemMailbox", 0x4000),
    ("MailForestContact", 0x8000),
    ("User", 0x10000),
    ("Contact", 0x20000),
    ("UniversalDistributionGroup", 0x40000),
    ("UniversalSecurityGroup", 0x80000),
    ("NonUniversalGroup", 0x100000),
    ("DisabledUser", 0x200000),
    ("MicrosoftExchange", 0x400000),
    ("ArbitrationMailbox", 0x800000),
    ("MailboxPlan", 0x1000000),
    ("LinkedUser", 0x2000000),
    ("RoomList", 0x10000000),
    ("DiscoveryMailbox", 0x20000000),
    ("RoleGroup", 0x40000000),
    ("RemoteUserMailbox", 0x80000000),
    ("Computer", 0x100000000),
    ("RemoteRoomMailbox", 0x200000000),
    ("RemoteEquipmentMailbox", 0x400000000),
    ("RemoteSharedMailbox", 0x800000000),
    ("PublicFolderMailbox", 0x1000000000),
    ("TeamMailbox", 0x2000000000),
    ("RemoteTeamMailbox", 0x4000000000),
    ("MonitoringMailbox", 0x8000000000),
    ("GroupMailbox", 0x10000000000),
    ("LinkedRoomMailbox", 0x20000000000),
    ("AuditLogMailbox", 0x40000000000),
    ("RemoteGroupMailbox", 0x80000000000),
    ("SchedulingMailbox", 0x100000000000),
    ("GuestMailUser", 0x200000000000),
    ("AuxAuditLogMailbox", 0x400000000000),
    ("SupervisoryReviewPolicyMailbox", 0x800000000000),
];

/// The canonical spelling of a `RecipientTypeDetails` name, if it is one.
pub fn details_name(s: &str) -> Option<&'static str> {
    DETAILS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(s))
        .map(|(n, _)| *n)
}

/// The numeric value of `RecipientTypeDetails` (what `msExchRecipientTypeDetails` holds).
pub fn details_value(name: &str) -> Option<u64> {
    DETAILS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| *v)
}

/// `RecipientTypeDetails` of a mailbox.
pub fn account_details(kind: AccountKind) -> &'static str {
    match kind {
        AccountKind::User => "UserMailbox",
        AccountKind::Shared => "SharedMailbox",
        AccountKind::Room => "RoomMailbox",
        AccountKind::Equipment => "EquipmentMailbox",
        AccountKind::Public => "PublicFolderMailbox",
    }
}

/// `RecipientType` for a `RecipientTypeDetails`: Shared, Room and Equipment mailboxes are `UserMailbox`.
pub fn recipient_type_of(details: &str) -> &'static str {
    match details {
        "UserMailbox"
        | "SharedMailbox"
        | "RoomMailbox"
        | "EquipmentMailbox"
        | "LinkedMailbox"
        | "LegacyMailbox"
        | "DiscoveryMailbox"
        | "ArbitrationMailbox"
        | "PublicFolderMailbox"
        | "MailboxPlan"
        | "AuditLogMailbox"
        | "AuxAuditLogMailbox"
        | "SupervisoryReviewPolicyMailbox" => "UserMailbox",
        "MailUser" => "MailUser",
        "MailContact" => "MailContact",
        "MailUniversalDistributionGroup" => "MailUniversalDistributionGroup",
        "MailUniversalSecurityGroup" => "MailUniversalSecurityGroup",
        "MailNonUniversalGroup" => "MailNonUniversalGroup",
        "DynamicDistributionGroup" => "DynamicDistributionGroup",
        "RoomList" => "MailUniversalDistributionGroup",
        "PublicFolder" => "PublicFolder",
        _ => "Invalid",
    }
}

/// `RecipientDisplayType` of a recipient by its `RecipientTypeDetails`: name and `msExchRecipientDisplayType` value.
pub fn display_type(details: &str) -> (&'static str, i32) {
    match details {
        "UserMailbox" | "LegacyMailbox" | "LinkedMailbox" => ("ACLableMailboxUser", 1_073_741_824),
        "SharedMailbox" => ("MailboxUser", 0),
        "RoomMailbox" => ("ConferenceRoomMailbox", 7),
        "EquipmentMailbox" => ("EquipmentMailbox", 8),
        "MailUniversalDistributionGroup" | "RoomList" => ("DistributionGroup", 1),
        "MailUniversalSecurityGroup" => ("SecurityDistributionGroup", 1_073_741_833),
        "DynamicDistributionGroup" => ("DynamicDistributionGroup", 3),
        "MailContact" | "MailUser" => ("RemoteMailUser", 6),
        "PublicFolder" => ("PublicFolder", 2),
        _ => ("MailboxUser", 0),
    }
}
