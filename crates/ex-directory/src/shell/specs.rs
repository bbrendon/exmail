//! The parameters of every command: names, types, parameter sets, mandatory parameters, positional parameters.
//! Names and types follow the cmdlets of Exchange Server 2019 (`Get-Command <cmdlet> | select -expand Parameters`).

use super::args::{EnumDef, Kind, Param, Spec, p};
use std::collections::HashMap;
use std::sync::OnceLock;

pub static MAILBOX_RIGHTS: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Management.RecipientTasks.MailboxRights",
    names: &[
        "FullAccess",
        "SendAs",
        "ExternalAccount",
        "DeleteItem",
        "ReadPermission",
        "ChangePermission",
        "ChangeOwner",
    ],
};
pub static STORE_MAILBOX_STATE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Management.StoreTasks.MailboxStateParameter",
    names: &["Disabled", "SoftDeleted"],
};
pub static RECIPIENT_ACCESS_RIGHT: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.RecipientAccessRight",
    names: &["SendAs"],
};
pub static TRACKING_DETAIL_LEVEL: EnumDef = EnumDef { ty: "Microsoft.Exchange.InfoWorker.Common.MessageTracking.MessageTrackingDetailLevel", names: &["Basic", "Verbose"] };
pub static TRACKING_REPORT_TEMPLATE: EnumDef = EnumDef { ty: "Microsoft.Exchange.InfoWorker.Common.MessageTracking.ReportTemplate", names: &["Summary", "RecipientPath"] };
pub static TRACKING_STATUS: EnumDef = EnumDef { ty: "Microsoft.Exchange.Management.Tracking._DeliveryStatus", names: &["Unsuccessful", "Pending", "Delivered", "Transferred", "Read"] };

pub static INHERITANCE: EnumDef = EnumDef {
    ty: "System.DirectoryServices.ActiveDirectorySecurityInheritance",
    names: &["None", "All", "Descendents", "SelfAndChildren", "Children"],
};
pub static ELC_FOLDER_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.ElcFolderType",
    names: crate::retention::FOLDER_TYPES,
};
pub static RETENTION_ACTION_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.RetentionActionType",
    names: crate::retention::ACTIONS,
};
pub static GROUP_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Management.RecipientTasks.GroupType",
    names: &["Distribution", "Security"],
};
pub static MEMBER_UPDATE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.Recipient.MemberUpdateType",
    names: &["Closed", "Open", "ApprovalRequired"],
};
pub static MAILBOX_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Management.RecipientTasks.ConvertibleMailboxSubType",
    names: &["Regular", "Shared", "Room", "Equipment"],
};
pub static EXTERNAL_OOF_OPTIONS: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.Recipient.ExternalOofOptions",
    names: &["InternalOnly", "External"],
};
pub static ACCEPTED_DOMAIN_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.AcceptedDomainType",
    names: &["Authoritative", "ExternalRelay", "InternalRelay"],
};
static CANONICALIZATION_TYPE: EnumDef = EnumDef { ty: "CanonicalizationType", names: &["Simple", "Relaxed"] };
pub static ALLOWED_OOF_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.AllowedOOFType",
    names: &["External", "ExternalLegacy", "None", "InternalLegacy"],
};
pub static REMOTE_CONTENT_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.ContentType",
    names: &["MimeHtmlText", "MimeText", "MimeHtml"],
};
pub static BYTE_ENCODER_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.ByteEncoderTypeFor7BitCharsetsEnum",
    names: &["Use7Bit", "UseQP", "UseBase64", "UseQPHtmlDetectTextPlain", "UseBase64HtmlDetectTextPlain", "UseQPHtml7BitTextPlain", "UseBase64Html7BitTextPlain", "Undefined"],
};
pub static SHIFT_JIS_CODE_PAGE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.PreferredInternetCodePageForShiftJisEnum",
    names: &["Undefined", "Iso2022Jp", "Esc2022Jp", "Sio2022Jp"],
};
pub static RECIPIENT_WRITE_SCOPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.RecipientWriteScopeType",
    names: &["None", "NotApplicable", "Organization", "MyGAL", "Self", "MyDirectReports", "OU", "CustomRecipientScope", "MyDistributionGroups", "MyExecutive", "ExclusiveRecipientScope", "MailboxICanDelegate", "AdministrativeUnit"],
};
pub static ROLE_ASSIGNEE_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.RoleAssigneeType",
    names: &["User", "SecurityGroup", "RoleAssignmentPolicy", "ExchangeServer", "RoleGroup", "LinkedRoleGroup", "Computer"],
};
pub static OOF_STATE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.InfoWorker.Common.OOF.OofState",
    names: &["Disabled", "Enabled", "Scheduled"],
};
pub static EXTERNAL_AUDIENCE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.InfoWorker.Common.OOF.ExternalAudience",
    names: &["None", "Known", "All"],
};
pub static CALENDAR_PROCESSING: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Storage.CalendarProcessingFlags",
    names: &["None", "AutoUpdate", "AutoAccept"],
};
pub static WELL_KNOWN: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.Recipient.WellKnownRecipientType",
    names: &[
        "None",
        "MailboxUsers",
        "Resources",
        "MailContacts",
        "MailGroups",
        "MailUsers",
        "AllRecipients",
    ],
};
pub static RECIPIENT_TYPE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.Recipient.RecipientType",
    names: &[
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
    ],
};
pub static RECIPIENT_TYPE_DETAILS: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.Recipient.RecipientTypeDetails",
    names: &[
        "None",
        "UserMailbox",
        "LinkedMailbox",
        "SharedMailbox",
        "LegacyMailbox",
        "RoomMailbox",
        "EquipmentMailbox",
        "MailContact",
        "MailUser",
        "MailUniversalDistributionGroup",
        "MailNonUniversalGroup",
        "MailUniversalSecurityGroup",
        "DynamicDistributionGroup",
        "PublicFolder",
        "SystemAttendantMailbox",
        "SystemMailbox",
        "MailForestContact",
        "User",
        "Contact",
        "UniversalDistributionGroup",
        "UniversalSecurityGroup",
        "NonUniversalGroup",
        "DisabledUser",
        "MicrosoftExchange",
        "ArbitrationMailbox",
        "MailboxPlan",
        "LinkedUser",
        "RoomList",
        "DiscoveryMailbox",
        "RoleGroup",
        "RemoteUserMailbox",
        "Computer",
        "RemoteRoomMailbox",
        "RemoteEquipmentMailbox",
        "RemoteSharedMailbox",
        "PublicFolderMailbox",
        "TeamMailbox",
        "RemoteTeamMailbox",
        "MonitoringMailbox",
        "GroupMailbox",
        "LinkedRoomMailbox",
        "AuditLogMailbox",
        "RemoteGroupMailbox",
        "SchedulingMailbox",
        "GuestMailUser",
        "AuxAuditLogMailbox",
        "SupervisoryReviewPolicyMailbox",
        "ExchangeSecurityGroup",
    ],
};

pub static AUTH_MECHANISM: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.SmtpSendConnectorConfig+AuthMechanisms",
    names: &[
        "None",
        "BasicAuth",
        "BasicAuthRequireTLS",
        "ExchangeServer",
        "ExternalAuthoritative",
    ],
};
pub static TLS_AUTH_LEVEL: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.TlsAuthLevel",
    names: &[
        "EncryptionOnly",
        "CertificateValidation",
        "DomainValidation",
    ],
};
pub static RECV_AUTH: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.AuthMechanisms",
    names: &[
        "None",
        "Tls",
        "Integrated",
        "BasicAuth",
        "BasicAuthRequireTLS",
        "ExchangeServer",
        "ExternalAuthoritative",
    ],
};
pub static PERMISSION_GROUPS: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.PermissionGroups",
    names: &[
        "None",
        "AnonymousUsers",
        "ExchangeUsers",
        "ExchangeServers",
        "ExchangeLegacyServers",
        "Partners",
        "Custom",
    ],
};
pub static RECV_USAGE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Management.SystemConfigurationTasks.NewReceiveConnector+UsageType",
    names: &["Custom", "Internet", "Internal", "Client", "Partner"],
};
pub static PROTOCOL_LOGGING: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.ProtocolLoggingLevel",
    names: &["None", "Verbose"],
};
pub static SIZE_MODE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.SizeMode",
    names: &["Disabled", "Enabled", "EnabledWithoutValue"],
};
pub static MESSAGE_RATE_SOURCE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.MessageRateSourceFlags",
    names: &["None", "IPAddress", "User", "All"],
};
pub static SERVER_ROLE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.ServerRole",
    names: &[
        "None", "Cafe", "Mailbox", "ClientAccess", "EopBackground", "UnifiedMessaging", "HubTransport", "Edge", "Monitoring", "CentralAdmin", "CentralAdminDatabase", "DomainController", "MDB", "ProvisionedServer", "LanguagePacks", "FrontendTransport", "All", "CafeArray", "FfoWebService", "OSP", "OfficeDns", "ManagementFrontEnd", "ManagementBackEnd", "SCOM", "CentralAdminFrontEnd", "NAT", "DHCP", "CM", "TF", "CY", "TC", "OC", "PAVC",
    ],
};
pub static SEND_USAGE: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Management.SystemConfigurationTasks.NewSendConnector+UsageType",
    names: &["Custom", "Internal", "Internet", "Partner"],
};

pub static LOGIN_OPTIONS: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.LoginOptions",
    names: &["PlainTextLogin", "PlainTextAuthentication", "SecureLogin"],
};
pub static MIME_TEXT_FORMAT: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.MimeTextFormat",
    names: &[
        "TextOnly",
        "HtmlOnly",
        "HtmlAndTextAlternative",
        "TextEnrichedOnly",
        "TextEnrichedAndTextAlternative",
        "BestBodyFormat",
        "Tnef",
    ],
};
pub static CALENDAR_RETRIEVAL: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.CalendarItemRetrievalOptions",
    names: &["iCalendar", "intranetUrl", "InternetUrl", "Custom"],
};
pub static DEVICE_ACCESS_LEVEL: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.DeviceAccessLevel",
    names: &["Allow", "Block", "Quarantine"],
};
pub static DEVICE_ACCESS_CHARACTERISTIC: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.DeviceAccessCharacteristic",
    names: &["DeviceType", "DeviceModel", "DeviceOS", "UserAgent"],
};
pub static AUTH_METHOD: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.AuthenticationMethod",
    names: &[
        "Basic", "Digest", "Ntlm", "Fba", "WindowsIntegrated", "LiveIdFba", "LiveIdBasic", "WSSecurity", "Certificate",
        "NegoEx", "OAuth", "Adfs", "Kerberos", "Negotiate", "LiveIdNegotiate", "Misconfigured",
    ],
};
pub static CLIENT_CERT_AUTH: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.ClientCertAuthTypes",
    names: &["Ignore", "Accepted", "Required"],
};
pub static SORT_ORDER: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.SortOrder",
    names: &["Ascending", "Descending"],
};

pub static EWS_ACCESS_POLICY: EnumDef = EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.EwsApplicationAccessPolicy",
    names: &crate::casmailbox::EwsAccessPolicy::NAMES,
};

pub const CUSTOM: [&str; 15] = [
    "CustomAttribute1",
    "CustomAttribute2",
    "CustomAttribute3",
    "CustomAttribute4",
    "CustomAttribute5",
    "CustomAttribute6",
    "CustomAttribute7",
    "CustomAttribute8",
    "CustomAttribute9",
    "CustomAttribute10",
    "CustomAttribute11",
    "CustomAttribute12",
    "CustomAttribute13",
    "CustomAttribute14",
    "CustomAttribute15",
];
pub const EXTENSION: [&str; 5] = [
    "ExtensionCustomAttribute1",
    "ExtensionCustomAttribute2",
    "ExtensionCustomAttribute3",
    "ExtensionCustomAttribute4",
    "ExtensionCustomAttribute5",
];
pub const CONDITIONAL: [&str; 15] = [
    "ConditionalCustomAttribute1",
    "ConditionalCustomAttribute2",
    "ConditionalCustomAttribute3",
    "ConditionalCustomAttribute4",
    "ConditionalCustomAttribute5",
    "ConditionalCustomAttribute6",
    "ConditionalCustomAttribute7",
    "ConditionalCustomAttribute8",
    "ConditionalCustomAttribute9",
    "ConditionalCustomAttribute10",
    "ConditionalCustomAttribute11",
    "ConditionalCustomAttribute12",
    "ConditionalCustomAttribute13",
    "ConditionalCustomAttribute14",
    "ConditionalCustomAttribute15",
];

/// Parameters every cmdlet accepts (PowerShell common parameters and the ones the shell handles itself).
fn common() -> Vec<Param> {
    vec![
        p("Confirm", Kind::Switch),
        p("WhatIf", Kind::Switch),
        p("ErrorAction", Kind::Str),
        p("WarningAction", Kind::Str),
        p("Verbose", Kind::Switch),
        p("Debug", Kind::Switch),
        p("DomainController", Kind::Str),
    ]
}

fn strs(names: &[&'static str]) -> Vec<Param> {
    names.iter().map(|n| p(n, Kind::Str)).collect()
}

fn customs() -> Vec<Param> {
    let mut v: Vec<Param> = CUSTOM.iter().map(|n| p(n, Kind::Str)).collect();
    v.extend(EXTENSION.iter().map(|n| p(n, Kind::Multi)));
    v
}

const PERSON: [&str; 17] = [
    "FirstName",
    "LastName",
    "Initials",
    "Department",
    "Company",
    "Office",
    "Title",
    "Phone",
    "MobilePhone",
    "Fax",
    "HomePhone",
    "WebPage",
    "City",
    "StateOrProvince",
    "CountryOrRegion",
    "PostalCode",
    "StreetAddress",
];

fn getter(extra: Vec<Param>) -> Vec<Param> {
    let mut v = vec![
        p("Identity", Kind::Str),
        p("Anr", Kind::Str),
        p("Filter", Kind::Str),
        p("ResultSize", Kind::Unlimited),
        p("SortBy", Kind::Str),
    ];
    v.extend(extra);
    v
}

fn build() -> HashMap<&'static str, &'static Spec> {
    let mut m: HashMap<&'static str, &'static Spec> = HashMap::new();
    let mut add = |cmdlet: &'static str,
                   mut params: Vec<Param>,
                   sets: &'static [&'static str],
                   positional: &'static [&'static str]| {
        params.extend(common());
        let params: &'static [Param] = Box::leak(params.into_boxed_slice());
        m.insert(
            cmdlet,
            Box::leak(Box::new(Spec {
                cmdlet,
                params,
                sets,
                positional,
            })),
        );
    };

    // ---- mailboxes
    {
        let mut v = vec![
            p("Name", Kind::Str).req(),
            p("Alias", Kind::Str),
            p("DisplayName", Kind::Str),
            p("FirstName", Kind::Str),
            p("LastName", Kind::Str),
            p("Initials", Kind::Str),
            p("PrimarySmtpAddress", Kind::Str),
            p("UserPrincipalName", Kind::Str).mandatory(&["Regular"]),
            p("Password", Kind::Str)
                .sets(&["Regular"])
                .mandatory(&["Regular"]),
            p("Office", Kind::Str),
            p("Phone", Kind::Str),
            p("OrganizationalUnit", Kind::Str),
            p("ResetPasswordOnNextLogon", Kind::Bool).sets(&["Regular"]),
            p("Shared", Kind::Switch)
                .sets(&["Shared"])
                .mandatory(&["Shared"]),
            p("Room", Kind::Switch).sets(&["Room"]).mandatory(&["Room"]),
            p("Equipment", Kind::Switch)
                .sets(&["Equipment"])
                .mandatory(&["Equipment"]),
            p("PublicFolder", Kind::Switch)
                .sets(&["PublicFolder"])
                .mandatory(&["PublicFolder"]),
            p("ResourceCapacity", Kind::Int).sets(&["Room", "Equipment"]),
            p("Database", Kind::Str),
            p("Archive", Kind::Switch),
            p("ArchiveDatabase", Kind::Str),
        ];
        v.extend(strs(&[]));
        v.push(p("ActiveSyncMailboxPolicy", Kind::Str));
        add(
            "New-Mailbox",
            v,
            &["Regular", "Shared", "Room", "Equipment", "PublicFolder"],
            &[],
        );
    }
    {
        let mut v = vec![
            p("Identity", Kind::Str).req(),
            p("Name", Kind::Str),
            p("PublicFolder", Kind::Switch),
            p("AddressBookPolicy", Kind::Str),
            p("Alias", Kind::Str),
            p("DisplayName", Kind::Str),
            p("PrimarySmtpAddress", Kind::Str),
            p("WindowsEmailAddress", Kind::Str),
            p("EmailAddresses", Kind::Multi),
            p("HiddenFromAddressListsEnabled", Kind::Bool),
            p("RequireSenderAuthenticationEnabled", Kind::Bool),
            p("AcceptMessagesOnlyFrom", Kind::Multi),
            p("AcceptMessagesOnlyFromDLMembers", Kind::Multi),
            p("AcceptMessagesOnlyFromSendersOrMembers", Kind::Multi),
            p("RejectMessagesFrom", Kind::Multi),
            p("RejectMessagesFromDLMembers", Kind::Multi),
            p("RejectMessagesFromSendersOrMembers", Kind::Multi),
            p("GrantSendOnBehalfTo", Kind::Multi),
            p("MessageCopyForSentAsEnabled", Kind::Bool),
            p("MessageCopyForSendOnBehalfEnabled", Kind::Bool),
            p("ForwardingAddress", Kind::Str),
            p("ForwardingSmtpAddress", Kind::Str),
            p("DeliverToMailboxAndForward", Kind::Bool),
            p("ExternalOofOptions", Kind::Enum(&EXTERNAL_OOF_OPTIONS)),
            p("ModerationEnabled", Kind::Bool),
            p("ModeratedBy", Kind::Multi),
            p("BypassModerationFromSendersOrMembers", Kind::Multi),
            p("SendModerationNotifications", Kind::Enum(&super::moderation::NOTIFICATION_FLAGS)),
            p("ResourceCapacity", Kind::Int),
            p("ResourceCustom", Kind::Multi),
            p("Type", Kind::Enum(&MAILBOX_TYPE)),
            p("UserPrincipalName", Kind::Str),
            p("Password", Kind::Str),
            p("Office", Kind::Str),
            p("Force", Kind::Switch),
            p("UseDatabaseQuotaDefaults", Kind::NBool),
            p("IssueWarningQuota", Kind::Str),
            p("ProhibitSendQuota", Kind::Str),
            p("ProhibitSendReceiveQuota", Kind::Str),
            p("RecoverableItemsQuota", Kind::Str),
            p("RecoverableItemsWarningQuota", Kind::Str),
            p("UseDatabaseRetentionDefaults", Kind::Bool),
            p("RetainDeletedItemsFor", Kind::Str),
            p("SingleItemRecoveryEnabled", Kind::Bool),
            p("LitigationHoldEnabled", Kind::Bool),
            p("LitigationHoldDuration", Kind::Str),
            p("LitigationHoldDate", Kind::Str),
            p("LitigationHoldOwner", Kind::Str),
            p("RetentionComment", Kind::Str),
            p("RetentionHoldEnabled", Kind::Bool),
            p("StartDateForRetentionHold", Kind::Str),
            p("EndDateForRetentionHold", Kind::Str),
            p("RetentionUrl", Kind::Str),
            p("RetentionPolicy", Kind::Str),
            p("ArchiveName", Kind::Multi),
            p("ArchiveQuota", Kind::Str),
            p("ArchiveWarningQuota", Kind::Str),
        ];
        v.push(p("MaxSendSize", Kind::Str));
        v.push(p("MaxReceiveSize", Kind::Str));
        v.push(p("RecipientLimits", Kind::Unlimited));
        v.push(p("MailTip", Kind::Str));
        v.push(p("MailTipTranslations", Kind::Multi));
        v.push(p("OldPassword", Kind::Str));
        v.push(p("NewPassword", Kind::Str));
        v.extend(customs());
        add("Set-Mailbox", v, &[], &["Identity"]);
    }
    add(
        "Get-Mailbox",
        getter(vec![
            p("RecipientTypeDetails", Kind::EnumList(&RECIPIENT_TYPE_DETAILS)),
            p("PublicFolder", Kind::Switch),
        ]),
        &[],
        &["Identity"],
    );
    add(
        "Get-MailboxStatistics",
        vec![
            p("Identity", Kind::Str),
            p("StoreMailboxIdentity", Kind::Str),
            p("Filter", Kind::Str),
            p("Database", Kind::Str),
            p("Server", Kind::Str),
            p("Archive", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Get-MailboxFolderStatistics",
        vec![
            p("Identity", Kind::Str).req(),
            p("FolderScope", Kind::Str),
            p("IncludeAnalysis", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Get-MailboxDatabase",
        vec![
            p("Identity", Kind::Str),
            p("Status", Kind::Switch),
            p("Server", Kind::Str),
            p("IncludePreExchange2013", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );
    add("Get-MailboxServer", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
    add("Get-ClientAccessService", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
    add(
        "Get-MailboxDatabaseCopyStatus",
        vec![p("Identity", Kind::Str), p("Server", Kind::Str), p("Active", Kind::Switch)],
        &[],
        &["Identity"],
    );
    add(
        "Set-MailboxDatabase",
        vec![
            p("Identity", Kind::Str).req(),
            p("IssueWarningQuota", Kind::Str),
            p("ProhibitSendQuota", Kind::Str),
            p("ProhibitSendReceiveQuota", Kind::Str),
            p("RecoverableItemsQuota", Kind::Str),
            p("RecoverableItemsWarningQuota", Kind::Str),
            p("DeletedItemRetention", Kind::Str),
            p("MailboxRetention", Kind::Str),
            p("JournalRecipient", Kind::Str),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Enable-Mailbox",
        vec![
            p("Identity", Kind::Str).req(),
            p("Archive", Kind::Switch),
            p("ArchiveName", Kind::Multi),
            p("ArchiveDatabase", Kind::Str),
            p("ArchiveGuid", Kind::Str),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Disable-Mailbox",
        vec![
            p("Identity", Kind::Str).req(),
            p("Archive", Kind::Switch),
            p("IgnoreLegalHold", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Remove-Mailbox",
        vec![
            p("Identity", Kind::Str).sets(&["Identity"]).mandatory(&["Identity"]),
            p("Permanent", Kind::Bool).sets(&["Identity"]),
            p("Force", Kind::Switch).sets(&["Identity"]),
            p("PublicFolder", Kind::Switch).sets(&["Identity"]),
            p("IgnoreLegalHold", Kind::Switch),
            p("Database", Kind::Str).sets(&["StoreMailboxIdentity"]).mandatory(&["StoreMailboxIdentity"]),
            p("StoreMailboxIdentity", Kind::Str).sets(&["StoreMailboxIdentity"]).mandatory(&["StoreMailboxIdentity"]),
        ],
        &["Identity", "StoreMailboxIdentity"],
        &["Identity"],
    );
    add(
        "Connect-Mailbox",
        vec![
            p("Identity", Kind::Str).req(),
            p("Database", Kind::Str).req(),
            p("User", Kind::Str),
            p("Alias", Kind::Str),
            p("Shared", Kind::Switch).sets(&["Shared"]).mandatory(&["Shared"]),
            p("Room", Kind::Switch).sets(&["Room"]).mandatory(&["Room"]),
            p("Equipment", Kind::Switch).sets(&["Equipment"]).mandatory(&["Equipment"]),
            p("Archive", Kind::Switch).sets(&["User"]),
            p("AllowLegacyDNMismatch", Kind::Switch).sets(&["User"]),
            p("Force", Kind::Switch),
        ],
        &["User", "Shared", "Room", "Equipment"],
        &["Identity", "Database"],
    );
    add(
        "Remove-StoreMailbox",
        vec![p("Database", Kind::Str).req(), p("Identity", Kind::Str).req(), p("MailboxState", Kind::Enum(&STORE_MAILBOX_STATE)).req()],
        &[],
        &[],
    );
    add(
        "Get-User",
        getter(vec![p(
            "RecipientTypeDetails",
            Kind::EnumList(&RECIPIENT_TYPE_DETAILS),
        )]),
        &[],
        &["Identity"],
    );
    {
        let mut v = vec![
            p("Identity", Kind::Str).req(),
            p("Name", Kind::Str),
            p("DisplayName", Kind::Str),
            p("Manager", Kind::Str),
            p("Notes", Kind::Str),
            p("WindowsEmailAddress", Kind::Str),
            p("UserPrincipalName", Kind::Str),
            p("AuthenticationPolicy", Kind::Str),
        ];
        v.extend(PERSON.iter().map(|n| p(n, Kind::Str)));
        add("Set-User", v, &[], &["Identity"]);
        let mut v = vec![
            p("Identity", Kind::Str).req(),
            p("Name", Kind::Str),
            p("DisplayName", Kind::Str),
            p("Manager", Kind::Str),
            p("Notes", Kind::Str),
            p("WindowsEmailAddress", Kind::Str),
        ];
        v.extend(PERSON.iter().map(|n| p(n, Kind::Str)));
        add("Set-Contact", v, &[], &["Identity"]);
    }
    add(
        "Get-Recipient",
        getter(vec![
            p("RecipientPreviewFilter", Kind::Str),
            p("Properties", Kind::List),
            p("RecipientType", Kind::EnumList(&RECIPIENT_TYPE)),
            p(
                "RecipientTypeDetails",
                Kind::EnumList(&RECIPIENT_TYPE_DETAILS),
            ),
        ]),
        &[],
        &["Identity"],
    );

    // ---- contacts and mail users
    for (n, g) in [("New-MailContact", false), ("New-MailUser", true)] {
        let mut v = vec![
            p("Name", Kind::Str).req(),
            p("ExternalEmailAddress", Kind::Str).req(),
            p("OrganizationalUnit", Kind::Str),
            p("Alias", Kind::Str),
            p("DisplayName", Kind::Str),
            p("FirstName", Kind::Str),
            p("LastName", Kind::Str),
            p("Initials", Kind::Str),
        ];
        let _ = g;
        if n == "New-MailContact" {
            v.push(p("PrimarySmtpAddress", Kind::Str));
        } else {
            v.push(p("UserPrincipalName", Kind::Str));
            v.push(p("Password", Kind::Str).req());
            v.push(p("ResetPasswordOnNextLogon", Kind::Bool));
        }
        add(n, v, &[], &[]);
    }
    for n in ["Set-MailContact", "Set-MailUser"] {
        let mut v = vec![
            p("Identity", Kind::Str).req(),
            p("Name", Kind::Str),
            p("Alias", Kind::Str),
            p("DisplayName", Kind::Str),
            p("ExternalEmailAddress", Kind::Str),
            p("EmailAddresses", Kind::Multi),
            p("HiddenFromAddressListsEnabled", Kind::Bool),
        ];
        v.push(p("MailTip", Kind::Str));
        v.push(p("MailTipTranslations", Kind::Multi));
        v.extend(customs());
        add(n, v, &[], &["Identity"]);
    }
    add("Get-Contact", getter(vec![]), &[], &["Identity"]);
    for n in ["Get-MailContact", "Get-MailUser"] {
        add(n, getter(vec![]), &[], &["Identity"]);
    }
    for n in ["Remove-MailContact", "Remove-MailUser"] {
        add(n, vec![p("Identity", Kind::Str).req()], &[], &["Identity"]);
    }

    // ---- distribution groups
    add(
        "New-DistributionGroup",
        vec![
            p("Name", Kind::Str).req(),
            p("Alias", Kind::Str),
            p("DisplayName", Kind::Str),
            p("PrimarySmtpAddress", Kind::Str),
            p("OrganizationalUnit", Kind::Str),
            p("Type", Kind::Enum(&GROUP_TYPE)),
            p("ManagedBy", Kind::List),
            p("Members", Kind::List),
            p("RoomList", Kind::Switch),
            p("MemberJoinRestriction", Kind::Enum(&MEMBER_UPDATE)),
            p("MemberDepartRestriction", Kind::Enum(&MEMBER_UPDATE)),
            p("RequireSenderAuthenticationEnabled", Kind::Bool),
            p("ModerationEnabled", Kind::Bool),
            p("ModeratedBy", Kind::Multi),
            p("SendModerationNotifications", Kind::Enum(&super::moderation::NOTIFICATION_FLAGS)),
            p("Notes", Kind::Str),
            p("CopyOwnerToMember", Kind::Switch),
            // Group naming policy; exmail has none, the switch changes nothing.
            p("IgnoreNamingPolicy", Kind::Switch),
        ],
        &[],
        &[],
    );
    {
        let mut v = vec![
            p("Identity", Kind::Str).req(),
            p("Name", Kind::Str),
            p("Alias", Kind::Str),
            p("DisplayName", Kind::Str),
            p("PrimarySmtpAddress", Kind::Str),
            p("WindowsEmailAddress", Kind::Str),
            p("EmailAddresses", Kind::Multi),
            p("ManagedBy", Kind::Multi),
            p("MemberJoinRestriction", Kind::Enum(&MEMBER_UPDATE)),
            p("MemberDepartRestriction", Kind::Enum(&MEMBER_UPDATE)),
            p("RequireSenderAuthenticationEnabled", Kind::Bool),
            p("ReportToOriginatorEnabled", Kind::Bool),
            p("ReportToManagerEnabled", Kind::Bool),
            p("SendOofMessageToOriginatorEnabled", Kind::Bool),
            p("HiddenFromAddressListsEnabled", Kind::Bool),
            p("GrantSendOnBehalfTo", Kind::Multi),
            p("AcceptMessagesOnlyFrom", Kind::Multi),
            p("AcceptMessagesOnlyFromDLMembers", Kind::Multi),
            p("AcceptMessagesOnlyFromSendersOrMembers", Kind::Multi),
            p("RejectMessagesFrom", Kind::Multi),
            p("RejectMessagesFromDLMembers", Kind::Multi),
            p("RejectMessagesFromSendersOrMembers", Kind::Multi),
            p("ModerationEnabled", Kind::Bool),
            p("ModeratedBy", Kind::Multi),
            p("BypassModerationFromSendersOrMembers", Kind::Multi),
            p("SendModerationNotifications", Kind::Enum(&super::moderation::NOTIFICATION_FLAGS)),
            p("RoomList", Kind::Switch),
            p("BypassSecurityGroupManagerCheck", Kind::Switch),
            p("IgnoreNamingPolicy", Kind::Switch),
        ];
        v.push(p("MailTip", Kind::Str));
        v.push(p("MailTipTranslations", Kind::Multi));
        v.extend(customs());
        add("Set-DistributionGroup", v, &[], &["Identity"]);
    }
    add(
        "Get-DistributionGroup",
        getter(vec![
            p(
                "RecipientTypeDetails",
                Kind::EnumList(&RECIPIENT_TYPE_DETAILS),
            ),
            p("ManagedBy", Kind::Str),
        ]),
        &[],
        &["Identity"],
    );
    add("Get-Group", getter(vec![]), &[], &["Identity"]);
    add(
        "Set-Group",
        vec![
            p("Identity", Kind::Str).req(),
            p("Name", Kind::Str),
            p("DisplayName", Kind::Str),
            p("Notes", Kind::Str),
            p("ManagedBy", Kind::Multi),
            p("Universal", Kind::Switch),
            p("BypassSecurityGroupManagerCheck", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Update-DistributionGroupMember",
        vec![
            p("Identity", Kind::Str).req(),
            p("Members", Kind::Multi),
            p("BypassSecurityGroupManagerCheck", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Remove-DistributionGroup",
        vec![
            p("Identity", Kind::Str).req(),
            p("BypassSecurityGroupManagerCheck", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );
    for n in [
        "Add-DistributionGroupMember",
        "Remove-DistributionGroupMember",
    ] {
        add(
            n,
            vec![
                p("Identity", Kind::Str).req(),
                p("Member", Kind::Str),
                p("BypassSecurityGroupManagerCheck", Kind::Switch),
            ],
            &[],
            &["Identity"],
        );
    }
    add(
        "Get-DistributionGroupMember",
        vec![
            p("Identity", Kind::Str).req(),
            p("ResultSize", Kind::Unlimited),
        ],
        &[],
        &["Identity"],
    );

    // ---- dynamic distribution groups
    {
        let mut v = vec![
            p("Name", Kind::Str).req(),
            p("Alias", Kind::Str),
            p("DisplayName", Kind::Str),
            p("PrimarySmtpAddress", Kind::Str),
            p("RecipientFilter", Kind::Str)
                .sets(&["Custom"])
                .mandatory(&["Custom"]),
            p("IncludedRecipients", Kind::EnumList(&WELL_KNOWN))
                .sets(&["Precanned"])
                .mandatory(&["Precanned"]),
            p("ConditionalDepartment", Kind::List).sets(&["Precanned"]),
            p("ConditionalCompany", Kind::List).sets(&["Precanned"]),
            p("ConditionalStateOrProvince", Kind::List).sets(&["Precanned"]),
            p("OrganizationalUnit", Kind::Str),
            p("RecipientContainer", Kind::Str),
            p("ModerationEnabled", Kind::Bool),
            p("ModeratedBy", Kind::Multi),
            p("SendModerationNotifications", Kind::Enum(&super::moderation::NOTIFICATION_FLAGS)),
        ];
        v.extend(
            CONDITIONAL
                .iter()
                .map(|n| p(n, Kind::List).sets(&["Precanned"])),
        );
        add(
            "New-DynamicDistributionGroup",
            v,
            &["Precanned", "Custom"],
            &[],
        );
        let mut v = vec![
            p("Identity", Kind::Str).req(),
            p("Name", Kind::Str),
            p("Alias", Kind::Str),
            p("DisplayName", Kind::Str),
            p("PrimarySmtpAddress", Kind::Str),
            p("WindowsEmailAddress", Kind::Str),
            p("EmailAddresses", Kind::Multi),
            p("ManagedBy", Kind::Str),
            p("RecipientFilter", Kind::Str),
            p("IncludedRecipients", Kind::EnumList(&WELL_KNOWN)),
            p("ConditionalDepartment", Kind::List),
            p("ConditionalCompany", Kind::List),
            p("ConditionalStateOrProvince", Kind::List),
            p("RequireSenderAuthenticationEnabled", Kind::Bool),
            p("ReportToOriginatorEnabled", Kind::Bool),
            p("ReportToManagerEnabled", Kind::Bool),
            p("SendOofMessageToOriginatorEnabled", Kind::Bool),
            p("HiddenFromAddressListsEnabled", Kind::Bool),
            p("GrantSendOnBehalfTo", Kind::Multi),
            p("AcceptMessagesOnlyFrom", Kind::Multi),
            p("AcceptMessagesOnlyFromDLMembers", Kind::Multi),
            p("AcceptMessagesOnlyFromSendersOrMembers", Kind::Multi),
            p("RejectMessagesFrom", Kind::Multi),
            p("RejectMessagesFromDLMembers", Kind::Multi),
            p("RejectMessagesFromSendersOrMembers", Kind::Multi),
            p("Notes", Kind::Str),
            p("ModerationEnabled", Kind::Bool),
            p("ModeratedBy", Kind::Multi),
            p("BypassModerationFromSendersOrMembers", Kind::Multi),
            p("SendModerationNotifications", Kind::Enum(&super::moderation::NOTIFICATION_FLAGS)),
            p("EmailAddressPolicyEnabled", Kind::Bool),
            p("RecipientContainer", Kind::Str),
            p("MailTip", Kind::Str),
            p("MailTipTranslations", Kind::Multi),
        ];
        v.extend(CONDITIONAL.iter().map(|n| p(n, Kind::List)));
        v.extend(customs());
        add("Set-DynamicDistributionGroup", v, &[], &["Identity"]);
        add(
            "Get-DynamicDistributionGroup",
            getter(vec![
                p("ManagedBy", Kind::Str),
                p("IncludeSystemObjects", Kind::Switch),
            ]),
            &[],
            &["Identity"],
        );
        add(
            "Remove-DynamicDistributionGroup",
            vec![p("Identity", Kind::Str).req()],
            &[],
            &["Identity"],
        );
    }

    // ---- mailbox permissions
    add(
        "Add-MailboxPermission",
        vec![
            p("Identity", Kind::Str).req(),
            p("User", Kind::Str).req(),
            p("AccessRights", Kind::EnumList(&MAILBOX_RIGHTS)).req(),
            p("InheritanceType", Kind::Enum(&INHERITANCE)),
            p("Deny", Kind::Switch),
            p("AutoMapping", Kind::NBool),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Remove-MailboxPermission",
        vec![
            p("Identity", Kind::Str).req(),
            p("User", Kind::Str).req(),
            p("AccessRights", Kind::EnumList(&MAILBOX_RIGHTS)).req(),
            p("InheritanceType", Kind::Enum(&INHERITANCE)),
            p("Deny", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Get-MailboxPermission",
        vec![
            p("Identity", Kind::Str).req(),
            p("User", Kind::Str),
            p("ResultSize", Kind::Unlimited),
        ],
        &[],
        &["Identity"],
    );
    for n in ["Add-ADPermission", "Remove-ADPermission"] {
        add(
            n,
            vec![
                p("Identity", Kind::Str).req(),
                p("User", Kind::Str).req(),
                p("ExtendedRights", Kind::List),
                p("AccessRights", Kind::List),
                p("InheritanceType", Kind::Enum(&INHERITANCE)),
                p("Deny", Kind::Switch),
                p("Properties", Kind::List),
                p("ChildObjectTypes", Kind::List),
                p("InheritedObjectType", Kind::Str),
            ],
            &[],
            &["Identity"],
        );
    }
    for n in ["Add-RecipientPermission", "Remove-RecipientPermission"] {
        add(
            n,
            vec![
                p("Identity", Kind::Str).req(),
                p("Trustee", Kind::Str).req(),
                p("AccessRights", Kind::EnumList(&RECIPIENT_ACCESS_RIGHT)).req(),
            ],
            &[],
            &["Identity"],
        );
    }
    add(
        "Get-RecipientPermission",
        vec![
            p("Identity", Kind::Str),
            p("Trustee", Kind::Str),
            p("AccessRights", Kind::EnumList(&RECIPIENT_ACCESS_RIGHT)),
            p("ResultSize", Kind::Unlimited),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Get-ADPermission",
        vec![p("Identity", Kind::Str).req(), p("User", Kind::Str)],
        &[],
        &["Identity"],
    );

    // ---- mailbox folders
    add(
        "Get-MailboxFolder",
        vec![
            p("Identity", Kind::Str),
            p("Recurse", Kind::Switch).sets(&["Recurse"]).mandatory(&["Recurse"]),
            p("GetChildren", Kind::Switch).sets(&["GetChildren"]).mandatory(&["GetChildren"]),
            p("MailFolderOnly", Kind::Switch).sets(&["Recurse", "GetChildren"]),
            p("ResultSize", Kind::Unlimited).sets(&["Recurse", "GetChildren"]),
        ],
        &["Identity", "Recurse", "GetChildren"],
        &["Identity"],
    );
    add(
        "New-MailboxFolder",
        vec![p("Name", Kind::Str).req(), p("Parent", Kind::Str).req()],
        &[],
        &["Name"],
    );

    // ---- a draft of the caller's own mailbox
    add(
        "New-MailMessage",
        vec![
            p("Body", Kind::Str),
            p("Subject", Kind::Str),
            p("BodyFormat", Kind::Enum(&super::mailmessage::BODY_FORMAT)),
        ],
        &[],
        &["Body"],
    );

    // ---- master category list
    add(
        "Get-MessageCategory",
        vec![p("Identity", Kind::Str), p("Mailbox", Kind::Str)],
        &[],
        &["Identity"],
    );

    // ---- folder permissions
    for n in ["Add-MailboxFolderPermission", "Set-MailboxFolderPermission"] {
        add(
            n,
            vec![
                p("Identity", Kind::Str).req(),
                p("User", Kind::Str).req(),
                p("AccessRights", Kind::List).req(),
            ],
            &[],
            &["Identity"],
        );
    }
    add(
        "Remove-MailboxFolderPermission",
        vec![p("Identity", Kind::Str).req(), p("User", Kind::Str).req()],
        &[],
        &["Identity"],
    );
    add(
        "Get-MailboxFolderPermission",
        vec![p("Identity", Kind::Str).req(), p("User", Kind::Str)],
        &[],
        &["Identity"],
    );

    // ---- automatic replies
    add(
        "Get-MailboxAutoReplyConfiguration",
        vec![p("Identity", Kind::Str).req()],
        &[],
        &["Identity"],
    );
    add(
        "Set-MailboxAutoReplyConfiguration",
        vec![
            p("Identity", Kind::Str).req(),
            p("AutoDeclineFutureRequestsWhenOOF", Kind::Bool),
            p("AutoReplyState", Kind::Enum(&OOF_STATE)),
            p("CreateOOFEvent", Kind::Bool),
            p("DeclineAllEventsForScheduledOOF", Kind::Bool),
            p("DeclineEventsForScheduledOOF", Kind::Bool),
            p("EventsToDeleteIDs", Kind::List),
            p("EndTime", Kind::Str),
            p("ExternalAudience", Kind::Enum(&EXTERNAL_AUDIENCE)),
            p("ExternalMessage", Kind::Str),
            p("InternalMessage", Kind::Str),
            p("DeclineMeetingMessage", Kind::Str),
            p("OOFEventSubject", Kind::Str),
            p("StartTime", Kind::Str),
            p("ForceUpdate", Kind::Switch),
        ],
        &[],
        &["Identity"],
    );

    // ---- the user's own settings
    add("Get-MailboxRegionalConfiguration", super::useroptions::regional_get_params(), &[], &["Identity"]);
    add("Set-MailboxRegionalConfiguration", super::useroptions::regional_set_params(), &[], &["Identity"]);
    add("Get-MailboxMessageConfiguration", super::useroptions::message_get_params(), &[], &["Identity"]);
    add("Set-MailboxMessageConfiguration", super::useroptions::message_set_params(), &[], &["Identity"]);
    add("Get-MailboxCalendarConfiguration", super::calendarconfig::get_params(), &[], &["Identity"]);
    add("Set-MailboxCalendarConfiguration", super::calendarconfig::set_params(), &[], &["Identity"]);

    // ---- calendar processing and junk e-mail
    {
        let bools = [
            "AllowConflicts",
            "AllowRecurringMeetings",
            "EnforceSchedulingHorizon",
            "ScheduleOnlyDuringWorkHours",
            "ForwardRequestsToDelegates",
            "DeleteAttachments",
            "DeleteComments",
            "RemovePrivateProperty",
            "DeleteSubject",
            "AddOrganizerToSubject",
            "DeleteNonCalendarItems",
            "TentativePendingApproval",
            "EnableResponseDetails",
            "OrganizerInfo",
            "AllRequestOutOfPolicy",
            "AllBookInPolicy",
            "AllRequestInPolicy",
            "AddAdditionalResponse",
            "RemoveOldMeetingMessages",
            "AddNewRequestsTentatively",
            "ProcessExternalMeetingMessages",
            "RemoveForwardedMeetingNotifications",
        ];
        let mut v = vec![
            p("Identity", Kind::Str).req(),
            p("AutomateProcessing", Kind::Enum(&CALENDAR_PROCESSING)),
            p("BookingWindowInDays", Kind::Int),
            p("MaximumDurationInMinutes", Kind::Int),
            p("ConflictPercentageAllowed", Kind::Int),
            p("MaximumConflictInstances", Kind::Int),
            p("AdditionalResponse", Kind::Str),
            p("BookInPolicy", Kind::Multi),
            p("RequestInPolicy", Kind::Multi),
            p("RequestOutOfPolicy", Kind::Multi),
            p("ResourceDelegates", Kind::Multi),
        ];
        v.extend(bools.iter().map(|n| p(n, Kind::NBool)));
        add("Set-CalendarProcessing", v, &[], &["Identity"]);
        add(
            "Get-CalendarProcessing",
            vec![
                p("Identity", Kind::Str).req(),
                p("ResultSize", Kind::Unlimited),
            ],
            &[],
            &["Identity"],
        );
        add(
            "Set-MailboxJunkEmailConfiguration",
            vec![
                p("Identity", Kind::Str).req(),
                p("Enabled", Kind::NBool),
                p("TrustedListsOnly", Kind::NBool),
                p("ContactsTrusted", Kind::NBool),
                p("TrustedSendersAndDomains", Kind::Multi),
                p("BlockedSendersAndDomains", Kind::Multi),
                p("TrustedRecipientsAndDomains", Kind::Multi),
                p("IgnoreDefaultScope", Kind::Switch),
            ],
            &[],
            &["Identity"],
        );
        add(
            "Get-MailboxJunkEmailConfiguration",
            vec![
                p("Identity", Kind::Str).req(),
                p("ReadFromDomainController", Kind::Switch),
                p("ResultSize", Kind::Unlimited),
            ],
            &[],
            &["Identity"],
        );
    }

    // ---- send connectors
    {
        // The parameters both tasks share (`NewSendConnector`, `SetSendConnector`; `SmtpSendConnectorConfig`).
        let shared = || {
            vec![
                p("AddressSpaces", Kind::Multi),
                p("SmartHosts", Kind::Multi),
                p("DNSRoutingEnabled", Kind::Bool),
                p("SmartHostAuthMechanism", Kind::Enum(&AUTH_MECHANISM)),
                p("AuthenticationCredential", Kind::Str),
                p("Port", Kind::Int),
                p("RequireTLS", Kind::Bool),
                p("TlsAuthLevel", Kind::Enum(&TLS_AUTH_LEVEL)),
                p("TlsDomain", Kind::Str),
                p("IgnoreSTARTTLS", Kind::Bool),
                p("Enabled", Kind::Bool),
                p("MaxMessageSize", Kind::Str),
                p("Fqdn", Kind::Str),
                p("Comment", Kind::Str),
                p("ConnectionInactivityTimeOut", Kind::Str),
                p("ProtocolLoggingLevel", Kind::Enum(&PROTOCOL_LOGGING)),
                p("Force", Kind::Switch),
            ]
        };
        let mut v = shared();
        v.retain(|x| x.name != "AddressSpaces");
        v.extend([
            p("Name", Kind::Str).req(),
            p("AddressSpaces", Kind::Multi).mandatory(&["AddressSpaces"]),
            p("Usage", Kind::Enum(&SEND_USAGE)),
            p("Internet", Kind::Switch),
            p("Internal", Kind::Switch),
            p("Partner", Kind::Switch),
            p("Custom", Kind::Switch),
        ]);
        add("New-SendConnector", v, &["AddressSpaces"], &["Name"]);
        let mut v = shared();
        v.push(p("Identity", Kind::Str).req());
        add("Set-SendConnector", v, &[], &["Identity"]);
        add(
            "Get-SendConnector",
            vec![p("Identity", Kind::Str), p("ResultSize", Kind::Unlimited)],
            &[],
            &["Identity"],
        );
        add(
            "Remove-SendConnector",
            vec![p("Identity", Kind::Str).req()],
            &[],
            &["Identity"],
        );
    }

    // ---- receive connectors (`NewReceiveConnector`, `SetReceiveConnector`, `GetReceiveConnector`, `RemoveReceiveConnector`)
    {
        let shared = || {
            let mut v = vec![
                p("AuthMechanism", Kind::EnumList(&RECV_AUTH)),
                p("Bindings", Kind::Multi),
                p("Comment", Kind::Str),
                p("RequireEHLODomain", Kind::Bool),
                p("Enabled", Kind::Bool),
                p("ConnectionTimeout", Kind::Str),
                p("ConnectionInactivityTimeout", Kind::Str),
                p("DefaultDomain", Kind::Str),
                p("Fqdn", Kind::Str),
                p("ServiceDiscoveryFqdn", Kind::Str),
                p("TlsCertificateName", Kind::Str),
                p("MessageRateLimit", Kind::Unlimited),
                p("MessageRateSource", Kind::EnumList(&MESSAGE_RATE_SOURCE)),
                p("MaxInboundConnection", Kind::Unlimited),
                p("MaxInboundConnectionPerSource", Kind::Unlimited),
                p("MaxHeaderSize", Kind::Str),
                p("MaxHopCount", Kind::Int),
                p("MaxLocalHopCount", Kind::Int),
                p("MaxLogonFailures", Kind::Int),
                p("MaxMessageSize", Kind::Str),
                p("MaxInboundConnectionPercentagePerSource", Kind::Int),
                p("MaxProtocolErrors", Kind::Unlimited),
                p("MaxRecipientsPerMessage", Kind::Int),
                p("PermissionGroups", Kind::EnumList(&PERMISSION_GROUPS)),
                p("ProtocolLoggingLevel", Kind::Enum(&PROTOCOL_LOGGING)),
                p("RemoteIPRanges", Kind::Multi),
                p("Banner", Kind::Str),
                p("SizeEnabled", Kind::Enum(&SIZE_MODE)),
                p("TarpitInterval", Kind::Str),
                p("AuthTarpitInterval", Kind::Str),
                p("MaxAcknowledgementDelay", Kind::Str),
                p("RequireTLS", Kind::Bool),
                p("EnableAuthGSSAPI", Kind::Bool),
                p("LiveCredentialEnabled", Kind::Bool),
                p("TransportRole", Kind::Enum(&SERVER_ROLE)),
            ];
            v.extend(
                crate::transport::receive::OPTIONS
                    .iter()
                    .map(|(n, _)| p(n, Kind::Bool)),
            );
            v
        };
        let mut v = shared();
        v.retain(|x| x.name != "Bindings" && x.name != "RemoteIPRanges");
        v.extend([
            p("Name", Kind::Str).req(),
            p("Server", Kind::Str),
            p("Bindings", Kind::Multi).mandatory(&["Internet", "Custom", "Partner"]),
            p("RemoteIPRanges", Kind::Multi)
                .mandatory(&["Internal", "Custom", "Client", "Partner"]),
            p("Internet", Kind::Switch)
                .sets(&["Internet"])
                .mandatory(&["Internet"]),
            p("Internal", Kind::Switch)
                .sets(&["Internal"])
                .mandatory(&["Internal"]),
            p("Client", Kind::Switch)
                .sets(&["Client"])
                .mandatory(&["Client"]),
            p("Partner", Kind::Switch)
                .sets(&["Partner"])
                .mandatory(&["Partner"]),
            p("Custom", Kind::Switch).sets(&["Custom"]),
            p("Usage", Kind::Enum(&RECV_USAGE))
                .sets(&["UsageType"])
                .mandatory(&["UsageType"]),
        ]);
        add(
            "New-ReceiveConnector",
            v,
            &[
                "Custom",
                "Internet",
                "Internal",
                "Client",
                "Partner",
                "UsageType",
            ],
            &["Name"],
        );
        let mut v = shared();
        v.push(p("Identity", Kind::Str).req());
        add("Set-ReceiveConnector", v, &[], &["Identity"]);
        add(
            "Get-ReceiveConnector",
            vec![
                p("Identity", Kind::Str).sets(&["Identity"]),
                p("Server", Kind::Str).sets(&["Server"]),
                p("ResultSize", Kind::Unlimited),
            ],
            &["Identity", "Server"],
            &["Identity"],
        );
        add(
            "Remove-ReceiveConnector",
            vec![p("Identity", Kind::Str).req()],
            &[],
            &["Identity"],
        );
    }

    // ---- transport config (`GetTransportConfig`, `SetTransportConfig`)
    {
        add(
            "Get-TransportConfig",
            vec![p("Identity", Kind::Str)],
            &[],
            &["Identity"],
        );
        add(
            "Set-TransportConfig",
            vec![
                p("Identity", Kind::Str),
                p("MaxReceiveSize", Kind::Str),
                p("MaxSendSize", Kind::Str),
                p("MaxRecipientEnvelopeLimit", Kind::Unlimited),
                p("InternalSMTPServers", Kind::Multi),
                p("Rfc2231EncodingEnabled", Kind::Bool),
                p("ExternalPostmasterAddress", Kind::Str),
                p("MaxDumpsterTime", Kind::Str),
                p("OpenDomainRoutingEnabled", Kind::Bool),
                p("JournalingReportNdrTo", Kind::Str),
                p("Force", Kind::Switch),
            ],
            &[],
            &["Identity"],
        );
    }

    // ---- user photos (`GetUserPhoto`, `SetUserPhoto`, `RemoveUserPhoto`)
    {
        add(
            "Get-UserPhoto",
            vec![p("Identity", Kind::Str), p("Preview", Kind::Switch), p("GroupMailbox", Kind::Switch), p("PhotoType", Kind::Str)],
            &[],
            &["Identity"],
        );
        add(
            "Set-UserPhoto",
            vec![
                p("Identity", Kind::Str).req(),
                p("PictureStream", Kind::Str).sets(&["UploadPhotoStream", "UploadPreview"]).mandatory(&["UploadPhotoStream"]),
                p("PictureData", Kind::Str).sets(&["UploadPhotoData", "UploadPreview"]).mandatory(&["UploadPhotoData"]),
                p("Cancel", Kind::Switch).sets(&["CancelPhoto"]).mandatory(&["CancelPhoto"]),
                p("Save", Kind::Switch).sets(&["SavePhoto"]).mandatory(&["SavePhoto"]),
                p("Preview", Kind::Switch).sets(&["UploadPreview"]).mandatory(&["UploadPreview"]),
                p("GroupMailbox", Kind::Switch),
                p("PhotoType", Kind::Str),
            ],
            &["Identity", "UploadPhotoData", "UploadPhotoStream", "CancelPhoto", "SavePhoto", "UploadPreview"],
            &["Identity"],
        );
        add(
            "Remove-UserPhoto",
            vec![
                p("Identity", Kind::Str).req(),
                p("ClearMailboxPhotoRecord", Kind::Switch).sets(&["ClearMailboxPhoto"]).mandatory(&["ClearMailboxPhoto"]),
                p("GroupMailbox", Kind::Switch),
                p("PhotoType", Kind::Str),
            ],
            &["Identity", "ClearMailboxPhoto"],
            &["Identity"],
        );
    }

    // ---- management roles and scopes (`NewManagementRoleAssignment`, `NewManagementScope`, ...; RbacTasks)
    {
        add(
            "New-ManagementRoleAssignment",
            vec![
                p("Name", Kind::Str),
                p("Role", Kind::Str).req(),
                p("User", Kind::Str).sets(&["User"]).mandatory(&["User"]),
                p("SecurityGroup", Kind::Str).sets(&["SecurityGroup"]).mandatory(&["SecurityGroup"]),
                p("Policy", Kind::Str).sets(&["Policy"]).mandatory(&["Policy"]),
                p("Delegating", Kind::Switch).sets(&["User", "SecurityGroup", "Policy"]),
                p("RecipientRelativeWriteScope", Kind::Enum(&RECIPIENT_WRITE_SCOPE)),
                p("CustomRecipientWriteScope", Kind::Str),
                p("ExclusiveRecipientWriteScope", Kind::Str),
                p("Force", Kind::Switch),
            ],
            &["User", "SecurityGroup", "Policy"],
            &["Name"],
        );
        add(
            "Get-ManagementRoleAssignment",
            vec![
                p("Identity", Kind::Str),
                p("Role", Kind::Str),
                p("RoleAssignee", Kind::Str),
                p("RoleAssigneeType", Kind::Enum(&ROLE_ASSIGNEE_TYPE)),
                p("Enabled", Kind::Bool),
                p("Delegating", Kind::Bool),
                p("Exclusive", Kind::Bool),
                p("RecipientWriteScope", Kind::Enum(&RECIPIENT_WRITE_SCOPE)),
                p("CustomRecipientWriteScope", Kind::Str),
                p("ExclusiveRecipientWriteScope", Kind::Str),
                p("GetEffectiveUsers", Kind::Bool),
            ],
            &[],
            &["Identity"],
        );
        add(
            "Set-ManagementRoleAssignment",
            vec![
                p("Identity", Kind::Str).req(),
                p("RecipientRelativeWriteScope", Kind::Enum(&RECIPIENT_WRITE_SCOPE)),
                p("CustomRecipientWriteScope", Kind::Str),
                p("RecipientOrganizationalUnitScope", Kind::Str),
                p("RecipientAdministrativeUnitScope", Kind::Str),
                p("CustomConfigWriteScope", Kind::Str),
                p("ExclusiveRecipientWriteScope", Kind::Str),
                p("ExclusiveConfigWriteScope", Kind::Str),
                p("Enabled", Kind::Bool),
            ],
            &[],
            &["Identity"],
        );
        add("Remove-ManagementRoleAssignment", vec![p("Identity", Kind::Str).req(), p("Force", Kind::Switch)], &[], &["Identity"]);
        add(
            "New-ManagementScope",
            vec![p("Name", Kind::Str).req(), p("RecipientRestrictionFilter", Kind::Str), p("RecipientRoot", Kind::Str), p("Exclusive", Kind::Switch), p("Force", Kind::Switch)],
            &[],
            &["Name"],
        );
        add("Get-ManagementScope", vec![p("Identity", Kind::Str), p("Exclusive", Kind::Bool), p("Orphan", Kind::Switch)], &[], &["Identity"]);
        add("Remove-ManagementScope", vec![p("Identity", Kind::Str).req(), p("Force", Kind::Switch)], &[], &["Identity"]);
    }

    // ---- management roles, role groups and role assignment policies (RbacTasks; shell/roles.rs)
    {
        add(
            "Get-ManagementRole",
            vec![
                p("Identity", Kind::Str),
                p("Cmdlet", Kind::Str),
                p("CmdletParameters", Kind::List),
                p("Recurse", Kind::Switch),
                p("GetChildren", Kind::Switch),
                p("RoleType", Kind::Str),
            ],
            &[],
            &["Identity"],
        );
        add(
            "Get-RoleGroup",
            vec![p("Identity", Kind::Str), p("Filter", Kind::Str), p("ResultSize", Kind::Int), p("ShowPartnerLinked", Kind::Switch), p("SortBy", Kind::Str)],
            &[],
            &["Identity"],
        );
        add(
            "New-RoleGroup",
            vec![
                p("Name", Kind::Str).req(),
                p("SamAccountName", Kind::Str),
                p("ManagedBy", Kind::List),
                p("Members", Kind::List),
                p("Roles", Kind::List),
                p("RecipientOrganizationalUnitScope", Kind::Str),
                p("CustomRecipientWriteScope", Kind::Str),
                p("CustomConfigWriteScope", Kind::Str),
                p("Description", Kind::Str),
                p("DisplayName", Kind::Str),
            ],
            &[],
            &["Name"],
        );
        add(
            "Set-RoleGroup",
            vec![
                p("Identity", Kind::Str).req(),
                p("ManagedBy", Kind::List),
                p("DisplayName", Kind::Str),
                p("Description", Kind::Str),
                p("BypassSecurityGroupManagerCheck", Kind::Switch),
            ],
            &[],
            &["Identity"],
        );
        add("Remove-RoleGroup", vec![p("Identity", Kind::Str).req(), p("BypassSecurityGroupManagerCheck", Kind::Switch)], &[], &["Identity"]);
        add("Add-RoleGroupMember", vec![p("Identity", Kind::Str).req(), p("Member", Kind::Str).req(), p("BypassSecurityGroupManagerCheck", Kind::Switch)], &[], &["Identity", "Member"]);
        add("Remove-RoleGroupMember", vec![p("Identity", Kind::Str).req(), p("Member", Kind::Str).req(), p("BypassSecurityGroupManagerCheck", Kind::Switch)], &[], &["Identity", "Member"]);
        add("Update-RoleGroupMember", vec![p("Identity", Kind::Str).req(), p("Members", Kind::List), p("BypassSecurityGroupManagerCheck", Kind::Switch)], &[], &["Identity"]);
        add("Get-RoleGroupMember", vec![p("Identity", Kind::Str).req(), p("ResultSize", Kind::Int)], &[], &["Identity"]);
        add("Get-RoleAssignmentPolicy", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
        add("New-RoleAssignmentPolicy", vec![p("Name", Kind::Str).req(), p("Description", Kind::Str), p("IsDefault", Kind::Switch), p("Roles", Kind::List)], &[], &["Name"]);
        add("Remove-RoleAssignmentPolicy", vec![p("Identity", Kind::Str).req()], &[], &["Identity"]);
        add("Set-RoleAssignmentPolicy", vec![p("Identity", Kind::Str).req(), p("Description", Kind::Str), p("IsDefault", Kind::Bool)], &[], &["Identity"]);
    }

    // ---- messaging records management (`NewRetentionPolicyTag` ... `StartElcAssistant`)
    {
        let tag_params = || {
            vec![
                p("Comment", Kind::Str),
                p("LocalizedComment", Kind::Multi),
                p("LocalizedRetentionPolicyTagName", Kind::Multi),
                p("MustDisplayCommentEnabled", Kind::Bool),
                p("RetentionId", Kind::Str),
                p("SystemTag", Kind::Bool),
                p("MessageClass", Kind::Str),
                p("RetentionEnabled", Kind::Bool),
                p("RetentionAction", Kind::Enum(&RETENTION_ACTION_TYPE)),
                p("AgeLimitForRetention", Kind::Str),
                p("Type", Kind::Enum(&ELC_FOLDER_TYPE)),
            ]
        };
        let mut v = vec![p("Name", Kind::Str).req(), p("IsDefaultAutoGroupPolicyTag", Kind::Switch), p("IsDefaultModeratedRecipientsPolicyTag", Kind::Switch)];
        v.extend(tag_params());
        add("New-RetentionPolicyTag", v, &[], &["Name"]);
        let mut v = vec![
            p("Identity", Kind::Str),
            p("Mailbox", Kind::Str),
            p("OptionalInMailbox", Kind::List),
            p("Name", Kind::Str),
            p("IsDefaultAutoGroupPolicyTag", Kind::Bool),
            p("IsDefaultModeratedRecipientsPolicyTag", Kind::Bool),
            p("LegacyManagedFolder", Kind::Str),
        ];
        v.extend(tag_params());
        add("Set-RetentionPolicyTag", v, &[], &["Identity"]);
        add(
            "Get-RetentionPolicyTag",
            vec![p("Identity", Kind::Str), p("IncludeSystemTags", Kind::Switch), p("Types", Kind::List), p("Mailbox", Kind::Str), p("OptionalInMailbox", Kind::Switch)],
            &[],
            &["Identity"],
        );
        add("Remove-RetentionPolicyTag", vec![p("Identity", Kind::Str).req()], &[], &["Identity"]);
        add(
            "New-RetentionPolicy",
            vec![
                p("Name", Kind::Str).req(),
                p("RetentionPolicyTagLinks", Kind::List),
                p("IsDefault", Kind::Switch),
                p("IsDefaultArbitrationMailbox", Kind::Switch),
                p("RetentionId", Kind::Str),
            ],
            &[],
            &["Name"],
        );
        add(
            "Set-RetentionPolicy",
            vec![
                p("Identity", Kind::Str).req(),
                p("Name", Kind::Str),
                p("RetentionPolicyTagLinks", Kind::Multi),
                p("IsDefault", Kind::Bool),
                p("IsDefaultArbitrationMailbox", Kind::Bool),
                p("RetentionId", Kind::Str),
            ],
            &[],
            &["Identity"],
        );
        add("Get-RetentionPolicy", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
        add("Remove-RetentionPolicy", vec![p("Identity", Kind::Str).req(), p("Force", Kind::Switch)], &[], &["Identity"]);
        add("Start-ManagedFolderAssistant", vec![p("Identity", Kind::Str).req()], &[], &["Identity"]);
    }

    // ---- accepted domains (`GetAcceptedDomain`, `NewAcceptedDomain`, `SetAcceptedDomain`, `RemoveAcceptedDomain`)
    {
        add("Get-AcceptedDomain", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
        add("Get-ExchangeServer", vec![p("Identity", Kind::Str), p("Status", Kind::Switch)], &[], &["Identity"]);
        add(
            "Get-SecurityPrincipal",
            vec![
                p("Identity", Kind::Str),
                p("OrganizationalUnit", Kind::Str),
                p("IncludeDomainLocalFrom", Kind::Str),
                p("ResultSize", Kind::Unlimited),
                p("Types", Kind::EnumList(&super::server::SECURITY_PRINCIPAL_TYPE)),
                p("RoleGroupAssignable", Kind::Switch),
                p("Filter", Kind::Str),
            ],
            &[],
            &["Identity"],
        );
        add(
            "Enable-MailUser",
            vec![
                p("Identity", Kind::Str).req(),
                p("ExternalEmailAddress", Kind::Str),
                p("Alias", Kind::Str),
                p("DisplayName", Kind::Str),
                p("PrimarySmtpAddress", Kind::Str),
                p("MessageFormat", Kind::Str),
                p("MessageBodyFormat", Kind::Str),
                p("MacAttachmentFormat", Kind::Str),
                p("UsePreferMessageFormat", Kind::Bool),
            ],
            &[],
            &["Identity"],
        );
        add("Get-OrganizationalUnit", vec![p("Identity", Kind::Str), p("IncludeContainers", Kind::Switch), p("SearchText", Kind::Str), p("SingleNodeOnly", Kind::Switch), p("ResultSize", Kind::Str)], &[], &["Identity"]);
        add("Get-UserPrincipalNamesSuffix", vec![p("OrganizationalUnit", Kind::Str)], &[], &[]);
        add(
            "New-AcceptedDomain",
            vec![
                p("Name", Kind::Str).req(),
                p("DomainName", Kind::Str).req(),
                p("DomainType", Kind::Enum(&ACCEPTED_DOMAIN_TYPE)),
                p("EmailOnly", Kind::Bool),
                p("MatchSubDomains", Kind::Bool),
                p("OutboundOnly", Kind::Bool),
                p("SkipDnsProvisioning", Kind::Switch),
                p("SkipDomainNameValidation", Kind::Switch),
            ],
            &[],
            &["Name"],
        );
        add(
            "Set-AcceptedDomain",
            vec![
                p("Identity", Kind::Str).req(),
                p("Name", Kind::Str),
                p("DomainType", Kind::Enum(&ACCEPTED_DOMAIN_TYPE)),
                p("AddressBookEnabled", Kind::Bool),
                p("MakeDefault", Kind::Bool),
                p("MatchSubDomains", Kind::Bool),
                p("OutboundOnly", Kind::Bool),
                p("PendingCompletion", Kind::Bool),
                p("PendingRemoval", Kind::Bool),
            ],
            &[],
            &["Identity"],
        );
        add("Remove-AcceptedDomain", vec![p("Identity", Kind::Str).req()], &[], &["Identity"]);
    }

    // ---- certificates (`Get-/Set-AcmeConfig` and `-Acme` are ours; the parameters of Exchange that would do nothing here are not there)
    {
        add(
            "Get-ExchangeCertificate",
            vec![p("Identity", Kind::Str).sets(&["Identity"]), p("Thumbprint", Kind::Str).sets(&["Thumbprint"]), p("DomainName", Kind::List), p("Server", Kind::Str)],
            &["Identity", "Thumbprint"],
            &["Identity"],
        );
        add("New-ExchangeCertificate", vec![p("Acme", Kind::Switch), p("Force", Kind::Switch)], &[], &[]);
        add("Get-AcmeConfig", vec![], &[], &[]);
        add(
            "Set-AcmeConfig",
            vec![
                p("AcceptTermsOfService", Kind::Bool),
                p("ContactEmail", Kind::Str),
                p("DirectoryUrl", Kind::Str),
                p("DomainName", Kind::Multi),
                p("Enabled", Kind::Bool),
                p("Force", Kind::Switch),
                p("HttpListen", Kind::Str),
                p("RootCertificateFile", Kind::Str),
            ],
            &[],
            &[],
        );
    }

    // ---- DKIM (Exchange Online; the parameters that lead to records in Microsoft's zone are not there)
    {
        let canonicalization = || [p("BodyCanonicalization", Kind::Enum(&CANONICALIZATION_TYPE)), p("HeaderCanonicalization", Kind::Enum(&CANONICALIZATION_TYPE))];
        add("Get-DkimSigningConfig", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
        let mut new = vec![p("DomainName", Kind::Str).req(), p("Enabled", Kind::Bool).req(), p("AdminDisplayName", Kind::Str), p("KeySize", Kind::Int)];
        new.extend(canonicalization());
        add("New-DkimSigningConfig", new, &[], &["DomainName", "Enabled"]);
        // -Force is ours, see `shell/dkim.rs`.
        add("Rotate-DkimSigningConfig", vec![p("Identity", Kind::Str).req(), p("KeySize", Kind::Int), p("Force", Kind::Switch)], &[], &["Identity"]);
        let mut set = vec![p("Identity", Kind::Str).req(), p("AdminDisplayName", Kind::Str), p("Enabled", Kind::Bool)];
        set.extend(canonicalization());
        add("Set-DkimSigningConfig", set, &[], &["Identity"]);
    }

    // ---- DMARC checks of incoming mail (Exchange Online; only the parameters this server acts on). The cmdlet checks the
    // actions itself, to say why `Quarantine` is not there.
    add("Get-AntiPhishPolicy", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
    add(
        "Set-AntiPhishPolicy",
        vec![
            p("Identity", Kind::Str).req(),
            p("AdminDisplayName", Kind::Str),
            p("DmarcQuarantineAction", Kind::Str),
            p("DmarcRejectAction", Kind::Str),
            p("Enabled", Kind::Bool),
            p("HonorDmarcPolicy", Kind::Bool),
        ],
        &[],
        &["Identity"],
    );

    // ---- remote domains (`NewRemoteDomain`, `GetRemoteDomain`, `SetRemoteDomain`, `RemoveRemoteDomain`)
    {
        add("Get-RemoteDomain", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
        add("New-RemoteDomain", vec![p("Name", Kind::Str).req(), p("DomainName", Kind::Str).req(), p("Organization", Kind::Str)], &[], &["Name"]);
        add("Remove-RemoteDomain", vec![p("Identity", Kind::Str).req()], &[], &["Identity"]);
        add(
            "Set-RemoteDomain",
            vec![
                p("Identity", Kind::Str).req(),
                p("Name", Kind::Str),
                p("AllowedOOFType", Kind::Enum(&ALLOWED_OOF_TYPE)),
                p("AutoForwardEnabled", Kind::Bool),
                p("AutoReplyEnabled", Kind::Bool),
                p("ByteEncoderTypeFor7BitCharsets", Kind::Enum(&BYTE_ENCODER_TYPE)),
                p("CharacterSet", Kind::Str),
                p("ContentType", Kind::Enum(&REMOTE_CONTENT_TYPE)),
                p("DeliveryReportEnabled", Kind::Bool),
                p("DisplaySenderName", Kind::Bool),
                p("IsInternal", Kind::Bool),
                p("LineWrapSize", Kind::Unlimited),
                p("MeetingForwardNotificationEnabled", Kind::Bool),
                p("MessageCountThreshold", Kind::Int),
                p("NDRDiagnosticInfoEnabled", Kind::Bool),
                p("NDREnabled", Kind::Bool),
                p("NonMimeCharacterSet", Kind::Str),
                p("PreferredInternetCodePageForShiftJis", Kind::Enum(&SHIFT_JIS_CODE_PAGE)),
                p("RequiredCharsetCoverage", Kind::Int),
                p("TNEFEnabled", Kind::NBool),
                p("TargetDeliveryDomain", Kind::Bool),
                p("TrustedMailInboundEnabled", Kind::Bool),
                p("TrustedMailOutboundEnabled", Kind::Bool),
                p("UseSimpleDisplayName", Kind::Bool),
            ],
            &[],
            &["Identity"],
        );
    }

    // ---- transport rules (`GetTransportRule`, `NewTransportRule`, `SetTransportRule`, `RemoveTransportRule`, `EnableTransportRule`, `DisableTransportRule`)
    {
        add("Get-TransportRule", super::transportrule::get_params(), &[], &["Identity"]);
        add("New-TransportRule", super::transportrule::params(false), &[], &["Name"]);
        add("Set-TransportRule", super::transportrule::params(true), &[], &["Identity"]);
        for cmdlet in ["Remove-TransportRule", "Enable-TransportRule", "Disable-TransportRule"] {
            add(cmdlet, vec![p("Identity", Kind::Str).req()], &[], &["Identity"]);
        }
    }

    // ---- journal rules (`NewJournalRule`, `GetJournalRule`, `SetJournalRule`, `RemoveJournalRule`, `EnableJournalRule`, `DisableJournalRule`)
    {
        add("New-JournalRule", super::journalrule::new_params(), &[], &["Name"]);
        add("Get-JournalRule", vec![p("Identity", Kind::Str)], &[], &["Identity"]);
        add("Set-JournalRule", super::journalrule::set_params(), &[], &["Identity"]);
        for cmdlet in ["Remove-JournalRule", "Enable-JournalRule", "Disable-JournalRule"] {
            add(cmdlet, vec![p("Identity", Kind::Str).req()], &[], &["Identity"]);
        }
    }

    // ---- modern authentication (`NewAuthServer`, `SetAuthServer`, `NewAuthPolicy`, `SetOrganizationConfig`)
    {
        const META: &str = "AuthMetadataUrlParameterSet";
        const SECRET: &str = "AppSecretParameterSet";
        add(
            "New-AuthServer",
            vec![
                p("Name", Kind::Str).req(),
                p("AuthMetadataUrl", Kind::Str)
                    .sets(&[META])
                    .mandatory(&[META]),
                p("TrustAnySSLCertificate", Kind::Switch).sets(&[META]),
                p("GraphBaseUrl", Kind::Str).sets(&[META]),
                p("DomainName", Kind::List),
                p("Enabled", Kind::Bool),
                p("Type", Kind::Enum(&super::oauth::AUTH_SERVER_TYPE)).mandatory(&[SECRET]),
                p("AppSecret", Kind::Str)
                    .sets(&[SECRET])
                    .mandatory(&[SECRET]),
                p("IssuerIdentifier", Kind::Str)
                    .sets(&[SECRET])
                    .mandatory(&[SECRET]),
                p("TokenIssuingEndpoint", Kind::Str)
                    .sets(&[SECRET])
                    .mandatory(&[SECRET]),
                p("AuthorizationEndpoint", Kind::Str).sets(&[SECRET]),
                p("ApplicationIdentifier", Kind::Str).sets(&[SECRET]),
            ],
            &[META, SECRET],
            &["Name"],
        );
        add(
            "Get-AuthServer",
            vec![p("Identity", Kind::Str), p("ResultSize", Kind::Unlimited)],
            &[],
            &["Identity"],
        );
        add(
            "Set-AuthServer",
            vec![
                p("Identity", Kind::Str).req(),
                p("AuthMetadataUrl", Kind::Str),
                p("TrustAnySSLCertificate", Kind::Switch),
                p("RefreshAuthMetadata", Kind::Switch),
                p("DomainName", Kind::Multi),
                p("Enabled", Kind::Bool),
                p("AppSecret", Kind::Str),
                p("IssuerIdentifier", Kind::Str),
                p("TokenIssuingEndpoint", Kind::Str),
                p("ApplicationIdentifier", Kind::Str),
                p("IsDefaultAuthorizationEndpoint", Kind::Bool),
                p("GraphBaseUrl", Kind::Str),
            ],
            &[],
            &["Identity"],
        );
        add(
            "Remove-AuthServer",
            vec![p("Identity", Kind::Str).req()],
            &[],
            &["Identity"],
        );
        let switches = || {
            super::oauth::policy_switches()
                .into_iter()
                .map(|n| p(n, Kind::Switch))
        };
        let mut v = vec![p("Name", Kind::Str).req()];
        v.extend(switches());
        add("New-AuthenticationPolicy", v, &[], &["Name"]);
        let mut v = vec![p("Identity", Kind::Str).req()];
        v.extend(switches());
        add("Set-AuthenticationPolicy", v, &[], &["Identity"]);
        add(
            "Get-AuthenticationPolicy",
            vec![p("Identity", Kind::Str)],
            &[],
            &["Identity"],
        );
        add(
            "Remove-AuthenticationPolicy",
            vec![p("Identity", Kind::Str).req(), p("Force", Kind::Switch)],
            &[],
            &["Identity"],
        );
        add(
            "Get-OrganizationConfig",
            vec![p("Identity", Kind::Str)],
            &[],
            &["Identity"],
        );
        // The Adfs* parameters are in the set `AdfsAuthenticationParameter`.
        const ADFS: &[&str] = &["AdfsAuthenticationParameter"];
        add(
            "Set-OrganizationConfig",
            vec![
                p("OAuth2ClientProfileEnabled", Kind::Bool),
                p("DefaultAuthenticationPolicy", Kind::Str),
                p("ActivityBasedAuthenticationTimeoutInterval", Kind::Str),
                p("ActivityBasedAuthenticationTimeoutEnabled", Kind::Bool),
                p("MailTipsAllTipsEnabled", Kind::Bool),
                p("MailTipsExternalRecipientsTipsEnabled", Kind::Bool),
                p("MailTipsGroupMetricsEnabled", Kind::Bool),
                p("MailTipsLargeAudienceThreshold", Kind::Int),
                p("MailTipsMailboxSourcedTipsEnabled", Kind::Bool),
                p("AdfsIssuer", Kind::Str).sets(ADFS),
                p("AdfsAudienceUris", Kind::Multi).sets(ADFS),
                p("AdfsSignCertificateThumbprints", Kind::Multi).sets(ADFS),
                p("AdfsEncryptCertificateThumbprint", Kind::Str).sets(ADFS),
            ],
            &["Identity", "AdfsAuthenticationParameter"],
            &[],
        );
    }

    // ---- offline address book (`GetOfflineAddressBook`, `UpdateOfflineAddressBook`)
    add(
        "Get-OfflineAddressBook",
        vec![
            p("Identity", Kind::Str).sets(&["Identity"]),
            p("Server", Kind::Str)
                .sets(&["Server"])
                .mandatory(&["Server"]),
        ],
        &["Identity", "Server"],
        &["Identity"],
    );
    add(
        "Update-OfflineAddressBook",
        vec![p("Identity", Kind::Str).req(), p("Force", Kind::Switch)],
        &[],
        &["Identity"],
    );

    // ---- OWA virtual directory (`GetOwaVirtualDirectory`, `SetOwaVirtualDirectory`): the authentication methods
    add(
        "Get-OwaVirtualDirectory",
        vec![p("Identity", Kind::Str), p("Server", Kind::Str), p("ADPropertiesOnly", Kind::Switch)],
        &[],
        &["Identity"],
    );
    add(
        "Set-OwaVirtualDirectory",
        vec![
            p("Identity", Kind::Str).req(),
            p("AdfsAuthentication", Kind::Bool),
            p("FormsAuthentication", Kind::Bool),
            p("BasicAuthentication", Kind::Bool),
            p("WindowsAuthentication", Kind::Bool),
            p("OAuthAuthentication", Kind::Bool),
            p("InternalUrl", Kind::Str),
            p("ExternalUrl", Kind::Str),
        ],
        &[],
        &["Identity"],
    );

    // ---- OAuth setting of the other virtual directories (`vdir.rs`)
    for cmdlet in [
        "Get-AutodiscoverVirtualDirectory",
        "Get-WebServicesVirtualDirectory",
        "Get-OabVirtualDirectory",
        "Get-MapiVirtualDirectory",
        "Get-ActiveSyncVirtualDirectory",
        "Get-EcpVirtualDirectory",
        "Get-PowerShellVirtualDirectory",
    ] {
        add(cmdlet, vec![p("Identity", Kind::Str), p("Server", Kind::Str), p("ADPropertiesOnly", Kind::Switch)], &[], &["Identity"]);
    }
    add("Set-AutodiscoverVirtualDirectory", vec![p("Identity", Kind::Str).req(), p("OAuthAuthentication", Kind::Bool)], &[], &["Identity"]);
    let urls = || vec![p("Identity", Kind::Str).req(), p("InternalUrl", Kind::Str), p("ExternalUrl", Kind::Str)];
    let with = |extra: Vec<Param>| {
        let mut v = urls();
        v.extend(extra);
        v
    };
    add("Set-WebServicesVirtualDirectory", with(vec![p("OAuthAuthentication", Kind::Bool), p("Force", Kind::Switch)]), &[], &["Identity"]);
    add("Set-OabVirtualDirectory", with(vec![p("OAuthAuthentication", Kind::Bool)]), &[], &["Identity"]);
    add("Set-EcpVirtualDirectory", urls(), &[], &["Identity"]);
    add("Set-ActiveSyncVirtualDirectory", with(vec![p("ClientCertAuth", Kind::Enum(&CLIENT_CERT_AUTH))]), &[], &["Identity"]);
    add("Set-MapiVirtualDirectory", with(vec![p("IISAuthenticationMethods", Kind::EnumList(&AUTH_METHOD))]), &[], &["Identity"]);

    // ---- POP3 / IMAP4 settings (`GetPopImapConfiguration`, `SetPopImapConfiguration`) and the per-mailbox switches of
    // `Get-CASMailbox` / `Set-CASMailbox`; only what `ex-pop` and `ex-imap` act on or store
    {
        let common_set = || {
            vec![
                p("Server", Kind::Str),
                p("Banner", Kind::Str),
                p("LoginType", Kind::Enum(&LOGIN_OPTIONS)),
                p("AuthenticatedConnectionTimeout", Kind::Str),
                p("PreAuthenticatedConnectionTimeout", Kind::Str),
                p("MaxConnections", Kind::Int),
                p("MaxConnectionFromSingleIP", Kind::Int),
                p("MaxConnectionsPerUser", Kind::Int),
                p("MessageRetrievalMimeFormat", Kind::Enum(&MIME_TEXT_FORMAT)),
                p(
                    "CalendarItemRetrievalOption",
                    Kind::Enum(&CALENDAR_RETRIEVAL),
                ),
                p("EnableExactRFC822Size", Kind::Bool),
                p("SuppressReadReceipt", Kind::Bool),
            ]
        };
        add("Get-PopSettings", vec![p("Server", Kind::Str)], &[], &[]);
        add("Get-ImapSettings", vec![p("Server", Kind::Str)], &[], &[]);
        let mut pop = common_set();
        pop.push(p("MessageRetrievalSortOrder", Kind::Enum(&SORT_ORDER)));
        add("Set-PopSettings", pop, &[], &[]);
        add("Set-ImapSettings", common_set(), &[], &[]);
        // The switches that read more of the mailbox (`ActiveSyncDebugLogging` is what the control
        // panel's Phone page asks); exmail's object always carries the values.
        add(
            "Get-CASMailbox",
            getter(
                ["ActiveSyncDebugLogging", "ActiveSyncSuppressReadReceipt", "ProtocolSettings", "ReadIsOptimizedForAccessibility", "RecalculateHasActiveSyncDevicePartnership"]
                    .iter()
                    .map(|n| p(n, Kind::Switch))
                    .collect(),
            ),
            &[],
            &["Identity"],
        );
        let mut cas = vec![p("Identity", Kind::Str).req()];
        for names in [
            [
                "PopEnabled",
                "PopUseProtocolDefaults",
                "PopMessagesRetrievalMimeFormat",
                "PopEnableExactRFC822Size",
                "PopSuppressReadReceipt",
                "PopForceICalForCalendarRetrievalOption",
            ],
            [
                "ImapEnabled",
                "ImapUseProtocolDefaults",
                "ImapMessagesRetrievalMimeFormat",
                "ImapEnableExactRFC822Size",
                "ImapSuppressReadReceipt",
                "ImapForceICalForCalendarRetrievalOption",
            ],
        ] {
            cas.push(p(names[0], Kind::Bool));
            cas.push(p(names[1], Kind::Bool));
            cas.push(p(names[2], Kind::Enum(&MIME_TEXT_FORMAT)));
            cas.extend(names[3..].iter().map(|x| p(x, Kind::Bool)));
        }
        cas.push(p("ActiveSyncAllowedDeviceIDs", Kind::Multi));
        cas.push(p("ActiveSyncBlockedDeviceIDs", Kind::Multi));
        cas.push(p("ActiveSyncDebugLogging", Kind::Bool));
        cas.push(p("ActiveSyncMailboxPolicy", Kind::Str));
        // The switches `casmailbox` stores (`bool` and `bool?` there).
        cas.extend(["ActiveSyncEnabled", "OWAEnabled", "OWAforDevicesEnabled", "ECPEnabled", "MAPIEnabled"].map(|n| p(n, Kind::Bool)));
        cas.extend(["EwsEnabled", "EwsAllowOutlook", "EwsAllowMacOutlook", "EwsAllowEntourage"].map(|n| p(n, Kind::NBool)));
        cas.push(p("EwsApplicationAccessPolicy", Kind::Enum(&EWS_ACCESS_POLICY)));
        cas.push(p("EwsAllowList", Kind::Multi));
        cas.push(p("EwsBlockList", Kind::Multi));
        add("Set-CASMailbox", cas, &[], &["Identity"]);
    }

    // ---- ActiveSync device access (`GetActiveSyncOrganizationSettings`, `SetActiveSyncOrganizationSettings`,
    // `NewActiveSyncDeviceAccessRule`, `GetActiveSyncDeviceAccessRule`, `SetActiveSyncDeviceAccessRule`, `RemoveActiveSyncDeviceAccessRule`)
    {
        add(
            "Get-ActiveSyncOrganizationSettings",
            vec![p("Identity", Kind::Str)],
            &[],
            &["Identity"],
        );
        add(
            "Set-ActiveSyncOrganizationSettings",
            vec![
                p("Identity", Kind::Str),
                p("DefaultAccessLevel", Kind::Enum(&DEVICE_ACCESS_LEVEL)),
                p("UserMailInsert", Kind::Str),
                p("AllowAccessForUnSupportedPlatform", Kind::Bool),
                p("AllowRMSSupportForUnenlightenedApps", Kind::Bool),
                p("AdminMailRecipients", Kind::Multi),
                p("OtaNotificationMailInsert", Kind::Str),
            ],
            &["Identity"],
            &["Identity"],
        );
        add(
            "New-ActiveSyncDeviceAccessRule",
            vec![
                p("AccessLevel", Kind::Enum(&DEVICE_ACCESS_LEVEL)).req(),
                p("Characteristic", Kind::Enum(&DEVICE_ACCESS_CHARACTERISTIC)).req(),
                p("QueryString", Kind::Str).req(),
            ],
            &[],
            &[],
        );
        add(
            "Get-ActiveSyncDeviceClass",
            vec![p("Identity", Kind::Str), p("SortBy", Kind::Str), p("Filter", Kind::Str)],
            &[],
            &["Identity"],
        );
        add(
            "Get-ActiveSyncDeviceAccessRule",
            vec![p("Identity", Kind::Str)],
            &[],
            &["Identity"],
        );
        add(
            "Set-ActiveSyncDeviceAccessRule",
            vec![
                p("Identity", Kind::Str).req(),
                p("AccessLevel", Kind::Enum(&DEVICE_ACCESS_LEVEL)),
            ],
            &[],
            &["Identity"],
        );
        add(
            "Remove-ActiveSyncDeviceAccessRule",
            vec![p("Identity", Kind::Str).req()],
            &[],
            &["Identity"],
        );
    }

    super::mobilepolicy::specs(&mut add);
    super::activesync_legacy::specs(&mut add);

    // ---- ActiveSync devices (`GetMobileDevice`, `GetMobileDeviceStatistics`, `ClearMobileDevice`, `RemoveMobileDevice`);
    // the parameters are the ones of the lab Exchange SE
    {
        let client = || {
            vec![
                p("ActiveSync", Kind::Switch),
                p("OWAforDevices", Kind::Switch),
                p("UniversalOutlook", Kind::Switch),
                p("RestApi", Kind::Switch),
            ]
        };
        let mut get = vec![
            p("Identity", Kind::Str).sets(&["Identity"]),
            p("Mailbox", Kind::Str)
                .sets(&["Mailbox"])
                .mandatory(&["Mailbox"]),
            p("OrganizationalUnit", Kind::Str),
            p("ResultSize", Kind::Unlimited),
            p("SortBy", Kind::Str),
            p("Filter", Kind::Str),
            p("Monitoring", Kind::Switch),
        ];
        get.extend(client());
        add(
            "Get-MobileDevice",
            get,
            &["Identity", "Mailbox"],
            &["Identity"],
        );
        let mut stats = vec![
            p("Identity", Kind::Str)
                .sets(&["Identity"])
                .mandatory(&["Identity"]),
            p("Mailbox", Kind::Str)
                .sets(&["Mailbox"])
                .mandatory(&["Mailbox"]),
            p("GetMailboxLog", Kind::Switch),
            p("NotificationEmailAddresses", Kind::List),
            p("ShowRecoveryPassword", Kind::Switch),
        ];
        stats.extend(client());
        add(
            "Get-MobileDeviceStatistics",
            stats,
            &["Identity", "Mailbox"],
            &["Identity"],
        );
        add(
            "Clear-MobileDevice",
            vec![
                p("Identity", Kind::Str).req(),
                p("NotificationEmailAddresses", Kind::List),
                p("Cancel", Kind::Switch),
                p("AccountOnly", Kind::Switch),
            ],
            &[],
            &["Identity"],
        );
        add(
            "Remove-MobileDevice",
            vec![p("Identity", Kind::Str).req()],
            &[],
            &["Identity"],
        );
    }

    // ---- Inbox rules (`GetInboxRule`, `NewInboxRule`, `SetInboxRule`, `RemoveInboxRule`, `EnableInboxRule`, `DisableInboxRule`);
    // the parameters are the ones of the lab Exchange SE
    {
        static IMPORTANCE: EnumDef = EnumDef {
            ty: "Microsoft.Exchange.Data.Storage.Importance",
            names: &["Low", "Normal", "High"],
        };
        static SENSITIVITY: EnumDef = EnumDef {
            ty: "Microsoft.Exchange.Data.Storage.Sensitivity",
            names: &["Normal", "Personal", "Private", "CompanyConfidential"],
        };
        static MESSAGE_TYPE: EnumDef = EnumDef {
            ty: "Microsoft.Exchange.Data.Storage.InboxRuleMessageType",
            names: &[
                "AutomaticReply",
                "AutomaticForward",
                "Encrypted",
                "Calendaring",
                "CalendaringResponse",
                "PermissionControlled",
                "Voicemail",
                "Signed",
                "ApprovalRequest",
                "ReadReceipt",
                "NonDeliveryReport",
            ],
        };
        // the words, the recipients and the flags of a rule; each condition has its `ExceptIf` twin
        let rule_params = || -> Vec<Param> {
            let mut v: Vec<Param> = Vec::new();
            for n in [
                "BodyContainsWords",
                "FromAddressContainsWords",
                "HeaderContainsWords",
                "RecipientAddressContainsWords",
                "SubjectContainsWords",
                "SubjectOrBodyContainsWords",
            ] {
                v.push(p(n, Kind::Multi));
                v.push(p(
                    Box::leak(format!("ExceptIf{n}").into_boxed_str()),
                    Kind::Multi,
                ));
            }
            for n in ["From", "SentTo", "HasClassification"] {
                v.push(p(n, Kind::List));
                v.push(p(
                    Box::leak(format!("ExceptIf{n}").into_boxed_str()),
                    Kind::List,
                ));
            }
            for n in [
                "HasAttachment",
                "MyNameInCcBox",
                "MyNameInToBox",
                "MyNameInToOrCcBox",
                "MyNameNotInToBox",
                "SentOnlyToMe",
            ] {
                v.push(p(n, Kind::Bool));
                v.push(p(
                    Box::leak(format!("ExceptIf{n}").into_boxed_str()),
                    Kind::Bool,
                ));
            }
            for (n, e) in [
                ("WithImportance", &IMPORTANCE),
                ("WithSensitivity", &SENSITIVITY),
            ] {
                v.push(p(n, Kind::Enum(e)));
                v.push(p(
                    Box::leak(format!("ExceptIf{n}").into_boxed_str()),
                    Kind::Enum(e),
                ));
            }
            v.push(p("MessageTypeMatches", Kind::Enum(&MESSAGE_TYPE)));
            v.push(p("ExceptIfMessageTypeMatches", Kind::Enum(&MESSAGE_TYPE)));
            for n in [
                "FlaggedForAction",
                "ReceivedAfterDate",
                "ReceivedBeforeDate",
                "WithinSizeRangeMaximum",
                "WithinSizeRangeMinimum",
            ] {
                v.push(p(n, Kind::Str));
                v.push(p(
                    Box::leak(format!("ExceptIf{n}").into_boxed_str()),
                    Kind::Str,
                ));
            }
            v.push(p("ApplyCategory", Kind::Multi));
            v.push(p("ApplySystemCategory", Kind::Multi));
            v.push(p("DeleteSystemCategory", Kind::Multi));
            for n in ["CopyToFolder", "MoveToFolder"] {
                v.push(p(n, Kind::Str));
            }
            for n in ["ForwardAsAttachmentTo", "ForwardTo", "RedirectTo"] {
                v.push(p(n, Kind::List));
            }
            for n in [
                "DeleteMessage",
                "MarkAsRead",
                "PinMessage",
                "StopProcessingRules",
            ] {
                v.push(p(n, Kind::Bool));
            }
            v.push(p("MarkImportance", Kind::Enum(&IMPORTANCE)));
            v.push(p("Priority", Kind::Int));
            v.push(p("Mailbox", Kind::Str));
            v.push(p("Force", Kind::Switch));
            v.push(p("AlwaysDeleteOutlookRulesBlob", Kind::Switch));
            v
        };
        let mut new = rule_params();
        new.push(
            p("Name", Kind::Str)
                .sets(&["Identity"])
                .mandatory(&["Identity"]),
        );
        new.push(
            p("FromMessageId", Kind::Str)
                .sets(&["FromMessage"])
                .mandatory(&["FromMessage"]),
        );
        new.push(
            p("ValidateOnly", Kind::Switch)
                .sets(&["FromMessage"])
                .mandatory(&["FromMessage"]),
        );
        add(
            "New-InboxRule",
            new,
            &["Identity", "FromMessage"],
            &["Name"],
        );
        let mut set = rule_params();
        set.push(p("Identity", Kind::Str).req());
        set.push(p("Name", Kind::Str));
        add("Set-InboxRule", set, &[], &["Identity"]);
        add(
            "Get-InboxRule",
            vec![
                p("Identity", Kind::Str),
                p("Mailbox", Kind::Str),
                p("DescriptionTimeZone", Kind::Str),
                p("DescriptionTimeFormat", Kind::Str),
                p("IncludeHidden", Kind::Switch),
                p("SweepRules", Kind::Switch),
                p("BypassScopeCheck", Kind::Switch),
            ],
            &[],
            &["Identity"],
        );
        for name in ["Remove-InboxRule", "Enable-InboxRule", "Disable-InboxRule"] {
            add(
                name,
                vec![
                    p("Identity", Kind::Str).req(),
                    p("Mailbox", Kind::Str),
                    p("Force", Kind::Switch),
                    p("AlwaysDeleteOutlookRulesBlob", Kind::Switch),
                ],
                &[],
                &["Identity"],
            );
        }
    }

    // ---- queue viewer and message tracking (`QueueViewerTasks`, `TransportLogSearchTasks`)
    {
        let id = |m: bool| {
            let q = p("Identity", Kind::Str).sets(&["Identity"]);
            if m { q.mandatory(&["Identity"]) } else { q }
        };
        let by_identity = |extra: Vec<Param>| {
            let mut v = vec![
                id(true),
                p("Filter", Kind::Str)
                    .sets(&["Filter"])
                    .mandatory(&["Filter"]),
                p("Server", Kind::Str).sets(&["Filter"]),
            ];
            v.extend(extra);
            v
        };
        add(
            "Get-Queue",
            vec![
                id(false),
                p("Filter", Kind::Str).sets(&["Filter"]),
                p("Server", Kind::Str).sets(&["Filter"]),
                p("ResultSize", Kind::Unlimited),
                p("Include", Kind::Str),
                p("Exclude", Kind::Str),
            ],
            &["Filter", "Identity"],
            &["Identity"],
        );
        add(
            "Get-Message",
            vec![
                id(false),
                p("Queue", Kind::Str).sets(&["Queue"]),
                p("Filter", Kind::Str).sets(&["Filter"]),
                p("Server", Kind::Str).sets(&["Filter"]),
                p("ResultSize", Kind::Unlimited),
                p("IncludeRecipientInfo", Kind::Switch),
                p("IncludeComponentLatencyInfo", Kind::Switch),
            ],
            &["Filter", "Identity", "Queue"],
            &["Identity"],
        );
        add(
            "Retry-Queue",
            by_identity(vec![p("Resubmit", Kind::Bool)]),
            &["Identity", "Filter"],
            &["Identity"],
        );
        add(
            "Suspend-Message",
            by_identity(vec![]),
            &["Identity", "Filter"],
            &["Identity"],
        );
        add(
            "Resume-Message",
            by_identity(vec![]),
            &["Identity", "Filter"],
            &["Identity"],
        );
        add(
            "Remove-Message",
            by_identity(vec![p("WithNDR", Kind::Bool)]),
            &["Identity", "Filter"],
            &["Identity"],
        );
        add(
            "Search-MessageTrackingReport",
            vec![
                p("Identity", Kind::Str).req(),
                p("Sender", Kind::Str).sets(&["AsRecip"]).mandatory(&["AsRecip"]),
                p("Recipients", Kind::List).sets(&["AsSender"]),
                p("Subject", Kind::Str),
                p("ResultSize", Kind::Unlimited),
                p("MessageId", Kind::Str),
                p("MessageEntryId", Kind::Str),
                p("BypassDelegateChecking", Kind::Switch),
                p("DoNotResolve", Kind::Switch),
                p("TraceLevel", Kind::Str),
            ],
            &["AsSender", "AsRecip"],
            &["Identity"],
        );
        add(
            "Get-MessageTrackingReport",
            vec![
                p("Identity", Kind::Str).req(),
                p("RecipientPathFilter", Kind::Str),
                p("Recipients", Kind::List),
                p("ResultSize", Kind::Unlimited),
                p("DetailLevel", Kind::Enum(&TRACKING_DETAIL_LEVEL)),
                p("ReportTemplate", Kind::Enum(&TRACKING_REPORT_TEMPLATE)),
                p("DoNotResolve", Kind::Switch),
                p("Status", Kind::Enum(&TRACKING_STATUS)),
                p("BypassDelegateChecking", Kind::Switch),
                p("TraceLevel", Kind::Str),
            ],
            &[],
            &["Identity"],
        );
        add(
            "Get-MessageTrackingLog",
            vec![
                p("EventId", Kind::Str),
                p("Source", Kind::Str),
                p("Sender", Kind::Str),
                p("Recipients", Kind::List),
                p("MessageId", Kind::Str),
                p("InternalMessageId", Kind::Str),
                p("MessageSubject", Kind::Str),
                p("NetworkMessageId", Kind::Str),
                p("Reference", Kind::Str),
                p("Start", Kind::Str),
                p("End", Kind::Str),
                p("Server", Kind::Str),
                p("ResultSize", Kind::Unlimited),
            ],
            &[],
            &[],
        );
    }

    // ---- public folders
    add(
        "New-PublicFolder",
        vec![p("Name", Kind::Str).req(), p("Path", Kind::Str)],
        &[],
        &["Name"],
    );
    add(
        "Set-PublicFolder",
        vec![
            p("Identity", Kind::Str).req(),
            p("AgeLimit", Kind::Str),
            p("RetainDeletedItemsFor", Kind::Str),
            p("ProhibitPostQuota", Kind::Str),
            p("IssueWarningQuota", Kind::Str),
            p("MaxItemSize", Kind::Str),
            p("PerUserReadStateEnabled", Kind::Bool),
        ],
        &[],
        &["Identity"],
    );
    add("Set-MailPublicFolder", vec![p("Identity", Kind::Str).req(), p("DisplayName", Kind::Str), p("EmailAddresses", Kind::Multi)], &[], &["Identity"]);
    add(
        "Get-PublicFolder",
        vec![
            p("Identity", Kind::Str),
            p("GetChildren", Kind::Switch),
            p("Recurse", Kind::Switch),
            p("ResultSize", Kind::Unlimited),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Remove-PublicFolder",
        vec![p("Identity", Kind::Str).req(), p("Recurse", Kind::Switch)],
        &[],
        &["Identity"],
    );
    add(
        "Get-PublicFolderStatistics",
        vec![p("Identity", Kind::Str), p("ResultSize", Kind::Unlimited)],
        &[],
        &["Identity"],
    );
    add(
        "Enable-MailPublicFolder",
        vec![p("Identity", Kind::Str).req()],
        &[],
        &["Identity"],
    );
    add(
        "Disable-MailPublicFolder",
        vec![p("Identity", Kind::Str).req()],
        &[],
        &["Identity"],
    );
    add(
        "Get-MailPublicFolder",
        vec![
            p("Identity", Kind::Str),
            p("Filter", Kind::Str),
            p("Anr", Kind::Str),
            p("ResultSize", Kind::Unlimited),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Add-PublicFolderClientPermission",
        vec![
            p("Identity", Kind::Str).req(),
            p("User", Kind::Str).req(),
            p("AccessRights", Kind::List).req(),
        ],
        &[],
        &["Identity"],
    );
    add(
        "Remove-PublicFolderClientPermission",
        vec![p("Identity", Kind::Str).req(), p("User", Kind::Str).req()],
        &[],
        &["Identity"],
    );
    add(
        "Get-PublicFolderClientPermission",
        vec![p("Identity", Kind::Str).req(), p("User", Kind::Str)],
        &[],
        &["Identity"],
    );
    m
}

fn table() -> &'static HashMap<&'static str, &'static Spec> {
    static T: OnceLock<HashMap<&'static str, &'static Spec>> = OnceLock::new();
    T.get_or_init(build)
}

/// The spec of a cmdlet (name case-insensitive) with the name spelled as Exchange does.
pub fn find(name: &str) -> Option<(&'static str, &'static Spec)> {
    table()
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(k, v)| (*k, *v))
}

pub fn names() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = table().keys().copied().collect();
    v.sort_unstable();
    v
}

/// Every parameter name of every spec, for the conformance check against the real cmdlets.
pub fn all_params() -> Vec<(&'static str, Vec<&'static str>)> {
    let mut v: Vec<_> = table()
        .iter()
        .map(|(k, s)| (*k, s.params.iter().map(|p| p.name).collect::<Vec<_>>()))
        .collect();
    v.sort();
    v
}
