//! Directory data: recipient kinds, attributes, groups, permissions, booking policy and public folders.
//!
//! This module only stores and validates rows. Group expansion, dynamic filters and effective permissions
//! live in `ex-directory`, which caches everything read here and watches [`Store::directory_generation`].

use crate::{Account, Error, Folder, FolderRole, Result, Store, store};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Row, Sqlite};
use std::collections::HashMap;

/// Primary address of the hidden public-folder pseudo-account. `.invalid` never routes.
pub const PUBLIC_ACCOUNT_ADDRESS: &str = "public-folders@exsrv.invalid";
/// Display name of the folder that roots the public hierarchy (Exchange's `IPM_SUBTREE`).
pub const PUBLIC_ROOT_NAME: &str = "IPM_SUBTREE";

// ---------------------------------------------------------------------------------------------- kinds

/// What an account is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountKind {
    /// A person: the only kind that may log in.
    User,
    /// Shared mailbox (help@, billing@): no password, access by grant.
    Shared,
    Room,
    Equipment,
    /// The hidden pseudo-account holding the public folder tree. Never listed, never routable.
    Public,
}

impl AccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Shared => "shared",
            Self::Room => "room",
            Self::Equipment => "equipment",
            Self::Public => "public",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::User,
            Self::Shared,
            Self::Room,
            Self::Equipment,
            Self::Public,
        ]
        .into_iter()
        .find(|k| k.as_str().eq_ignore_ascii_case(s.trim()))
    }
    /// Rooms and equipment.
    pub fn is_resource(self) -> bool {
        matches!(self, Self::Room | Self::Equipment)
    }
    /// May the account's owner log in with a password (users only).
    pub fn may_login(self) -> bool {
        self == Self::User
    }
}

/// Who owns an object or value: this server's admin, or Active Directory synchronisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    Local,
    Ad,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Ad => "ad",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "local" => Some(Self::Local),
            "ad" => Some(Self::Ad),
            _ => None,
        }
    }
}

fn kind_of(s: &str) -> Result<AccountKind> {
    AccountKind::parse(s).ok_or_else(|| Error::Invalid(format!("unknown account kind {s}")))
}
fn source_of(s: &str) -> Source {
    Source::parse(s).unwrap_or_default()
}

/// Directory view of an account (the [`Account`] struct itself is unchanged for existing callers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountProfile {
    pub id: i64,
    pub kind: AccountKind,
    pub hidden: bool,
    pub source: Source,
    pub ad_guid: Option<String>,
    pub ad_dn: Option<String>,
    /// The AD user is disabled (`userAccountControl` ACCOUNTDISABLE), as last read by the AD sync.
    pub ad_disabled: bool,
}

/// A directory attribute value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub name: String,
    pub value: String,
    pub source: Source,
}

/// Attribute names: lower-case ASCII letters, digits, `_`, `-`, `.`.
/// Longest value (bytes) an attribute may hold.
pub fn attr_value_limit(name: &str) -> usize {
    if name == attrs::X500_ADDRESSES {
        attrs::MAX_X500_VALUE
    } else if name == attrs::ACCEPT_SENDERS || name == attrs::REJECT_SENDERS {
        attrs::MAX_SENDER_LIST
    } else {
        1024
    }
}

pub fn valid_attr_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
        })
}

/// Attribute names with a meaning to the server.
pub mod attrs {
    /// `AcceptMessagesOnlyFrom` and `...DLMembers` of a mailbox: recipient references separated by spaces.
    pub const ACCEPT_SENDERS: &str = "accept_senders";
    /// `RejectMessagesFrom` and `...DLMembers` of a mailbox, likewise.
    pub const REJECT_SENDERS: &str = "reject_senders";
    pub const MAX_SENDER_LIST: usize = 64 * 1024;
    /// `RequireSenderAuthenticationEnabled` of a mailbox (`true`, unset otherwise).
    pub const REQUIRE_SENDER_AUTH: &str = "require_sender_auth";
    pub const DEPARTMENT: &str = "department";
    pub const OFFICE: &str = "office";
    pub const COMPANY: &str = "company";
    pub const TITLE: &str = "title";
    pub const PHONE: &str = "phone";
    pub const MOBILE: &str = "mobile";
    /// Primary address of the manager.
    pub const MANAGER: &str = "manager";
    pub const CITY: &str = "city";
    pub const COUNTRY: &str = "country";
    /// Room/equipment: number of seats.
    pub const CAPACITY: &str = "capacity";
    /// `x500:` proxy addresses synchronised from AD (legacyExchangeDN of the old organisation), one per line.
    pub const X500_ADDRESSES: &str = "x500_addresses";
    /// The AD `objectSid` of a synchronised user in its string form (`S-1-5-21-...`).
    pub const OBJECT_SID: &str = "object_sid";
    /// The AD `sAMAccountName` of a synchronised user, the name in its Kerberos tickets.
    pub const SAM_ACCOUNT_NAME: &str = "sam_account_name";
    /// The AD `pwdLastSet` of a synchronised user (an opaque number here): a new value means a new password.
    pub const PWD_LAST_SET: &str = "pwd_last_set";
    /// Largest `x500_addresses` value in bytes (every other attribute: 1024). Exchange's `proxyAddresses` has no practical
    /// limit, and a mailbox migrated across versions carries many x500 values; the bound is for untrusted input.
    pub const MAX_X500_VALUE: usize = 64 * 1024;
    /// `RecipientContainer` of a dynamic group: the AD DN whose subtree the group's filter is applied to (AD sync).
    pub const RECIPIENT_CONTAINER: &str = "recipient_container";
    pub const BUILDING: &str = "building";
    pub const FLOOR: &str = "floor";
    pub const LOCATION: &str = "location";
    /// Room/equipment: comma separated features (`projector,whiteboard`).
    pub const FEATURES: &str = "features";
    /// `Name` (the directory object's name, unique among recipients) and `Alias` (`mailNickname`) of a recipient
    /// whose name is not its display name; absent: the display name and the local part of the address.
    pub const NAME: &str = "name";
    pub const ALIAS: &str = "alias";
    pub const FIRST_NAME: &str = "first_name";
    pub const LAST_NAME: &str = "last_name";
    pub const INITIALS: &str = "initials";
    /// `StateOrProvince` (`st`), `PostalCode`, `StreetAddress`, `Fax`, `HomePhone`, `Notes` (`info`).
    pub const STATE: &str = "state";
    pub const POSTAL_CODE: &str = "postal_code";
    pub const STREET: &str = "street";
    pub const FAX: &str = "fax";
    pub const HOME_PHONE: &str = "home_phone";
    /// `WebPage` (`wWWHomePage`).
    pub const WEB_PAGE: &str = "web_page";
    pub const NOTES: &str = "notes";
    /// `ResourceCustom` (the resource type labels of a room or equipment mailbox).
    pub const RESOURCE_CUSTOM: &str = "resource_custom";
    /// The attribute holding `CustomAttributeN` (`extensionAttributeN`), N in 1..=15.
    pub fn custom_attribute(n: u8) -> String {
        format!("custom_attribute_{n}")
    }
    /// The attribute holding `ExtensionCustomAttributeN`, N in 1..=5.
    pub fn extension_custom_attribute(n: u8) -> String {
        format!("extension_custom_attribute_{n}")
    }
}

// ---------------------------------------------------------------------------------------------- rights

/// Mailbox-level rights.
pub mod mailbox_rights {
    pub const FULL_ACCESS: u32 = 1;
    pub const SEND_AS: u32 = 2;
    pub const SEND_ON_BEHALF: u32 = 4;
    /// They
    /// are kept so `Get-MailboxPermission` shows what was granted; the server acts on `FULL_ACCESS` only.
    pub const DELETE_ITEM: u32 = 8;
    pub const READ_PERMISSION: u32 = 0x10;
    pub const CHANGE_PERMISSION: u32 = 0x20;
    pub const CHANGE_OWNER: u32 = 0x40;
    pub const EXTERNAL_ACCOUNT: u32 = 0x80;
    /// The rights the server acts on (FullAccess, SendAs, SendOnBehalf).
    pub const ALL: u32 = 7;
    /// Every right that can be stored.
    pub const ALL_STORED: u32 = 0xFF;
}

/// Folder rights (MS-OXCPERM / MS-OXCFOLD `frights*` bits) and the standard roles.
pub mod folder_rights {
    pub const READ_ANY: u32 = 0x001;
    pub const CREATE: u32 = 0x002;
    pub const EDIT_OWNED: u32 = 0x008;
    pub const DELETE_OWNED: u32 = 0x010;
    pub const EDIT_ANY: u32 = 0x020;
    pub const DELETE_ANY: u32 = 0x040;
    pub const CREATE_SUBFOLDER: u32 = 0x080;
    pub const OWNER: u32 = 0x100;
    pub const CONTACT: u32 = 0x200;
    pub const VISIBLE: u32 = 0x400;
    pub const FREE_BUSY_SIMPLE: u32 = 0x800;
    pub const FREE_BUSY_DETAILED: u32 = 0x1000;
    /// Every defined bit.
    pub const ALL: u32 = 0x1FFB;
    /// Every defined bit except the free/busy ones: what the Owner role has.
    pub const ROLE_OWNER: u32 = 0x7FB;
    pub const ROLE_PUBLISHING_EDITOR: u32 = 0x4FB;
    pub const ROLE_EDITOR: u32 = 0x47B;
    pub const ROLE_PUBLISHING_AUTHOR: u32 = 0x49B;
    pub const ROLE_AUTHOR: u32 = 0x41B;
    pub const ROLE_NONEDITING_AUTHOR: u32 = 0x413;
    pub const ROLE_REVIEWER: u32 = 0x401;
    pub const ROLE_CONTRIBUTOR: u32 = 0x402;
    pub const ROLE_NONE: u32 = 0x400;
    pub const ROLE_AVAILABILITY_ONLY: u32 = 0x800;
    pub const ROLE_LIMITED_DETAILS: u32 = 0x1800;

    /// Role names, most specific first.
    pub const ROLES: [(&str, u32); 11] = [
        ("owner", ROLE_OWNER),
        ("publishingeditor", ROLE_PUBLISHING_EDITOR),
        ("editor", ROLE_EDITOR),
        ("publishingauthor", ROLE_PUBLISHING_AUTHOR),
        ("author", ROLE_AUTHOR),
        ("noneditingauthor", ROLE_NONEDITING_AUTHOR),
        ("reviewer", ROLE_REVIEWER),
        ("contributor", ROLE_CONTRIBUTOR),
        ("none", ROLE_NONE),
        ("availabilityonly", ROLE_AVAILABILITY_ONLY),
        ("limiteddetails", ROLE_LIMITED_DETAILS),
    ];

    /// Parses a role name (`editor`, `NoneditingAuthor`, ...) or a number (`0x47b`, `1147`).
    pub fn parse(s: &str) -> Option<u32> {
        let t = s.trim().to_ascii_lowercase().replace(['-', '_', ' '], "");
        if let Some((_, v)) = ROLES.iter().find(|(n, _)| *n == t) {
            return Some(*v);
        }
        let n = match t.strip_prefix("0x") {
            Some(h) => u32::from_str_radix(h, 16).ok()?,
            None => t.parse().ok()?,
        };
        (n & !ALL == 0).then_some(n)
    }

    /// Name of the role with exactly these rights, if any.
    pub fn role_name(rights: u32) -> Option<&'static str> {
        ROLES.iter().find(|(_, v)| *v == rights).map(|(n, _)| *n)
    }
}

/// Who a permission entry is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Trustee {
    Account(i64),
    Group(i64),
    /// A mail contact or mail user without a mailbox (group owner lists only).
    Contact(i64),
    /// Everybody without a more specific entry (folders only).
    Default,
    /// Unauthenticated senders (folders only).
    Anonymous,
}

impl Trustee {
    pub(crate) fn columns(self) -> (&'static str, i64) {
        match self {
            Self::Account(id) => ("account", id),
            Self::Group(id) => ("group", id),
            Self::Contact(id) => ("contact", id),
            Self::Default => ("default", 0),
            Self::Anonymous => ("anonymous", 0),
        }
    }
    fn from_columns(kind: &str, id: i64) -> Result<Self> {
        match kind {
            "account" => Ok(Self::Account(id)),
            "group" => Ok(Self::Group(id)),
            "contact" => Ok(Self::Contact(id)),
            "default" => Ok(Self::Default),
            "anonymous" => Ok(Self::Anonymous),
            other => Err(Error::Invalid(format!("unknown trustee kind {other}"))),
        }
    }
}

/// A mailbox-level grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxGrant {
    pub account_id: i64,
    pub trustee: Trustee,
    pub rights: u32,
    pub automap: bool,
    /// Rights denied to the trustee (`Add-MailboxPermission -Deny`); a deny wins over every allow.
    pub deny: u32,
}

/// Rights on a group address (Send As / Send on behalf for a distribution group).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupGrant {
    pub group_id: i64,
    pub trustee: Trustee,
    pub rights: u32,
}

/// A folder ACL entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderAce {
    pub folder_id: i64,
    pub trustee: Trustee,
    pub rights: u32,
}

// ---------------------------------------------------------------------------------------------- groups

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: i64,
    /// Unique handle (`sales`); groups without an address are addressed by it.
    pub name: String,
    pub address: Option<String>,
    pub display_name: String,
    /// Dynamic group filter, an OPATH string as in `RecipientFilter` (see `ex-directory`); `None` for static groups.
    pub filter: Option<String>,
    /// Account kinds a dynamic filter is applied to. Legacy: Exchange's filter decides on `RecipientType`; the
    /// directory cache ignores this for filters created by the cmdlets.
    pub include_kinds: Vec<AccountKind>,
    /// Members are rooms: the group powers the Outlook Room Finder (`RecipientTypeDetails = RoomList`).
    pub room_list: bool,
    pub hidden: bool,
    /// Refuse mail that does not come from an authenticated sender (`RequireSenderAuthenticationEnabled`).
    pub internal_only: bool,
    pub source: Source,
    pub ad_dn: Option<String>,
    /// Mail-enabled security group (`GroupType` Security) instead of a distribution group.
    pub security: bool,
    /// `MemberJoinRestriction`: `Closed` (default), `Open` or `ApprovalRequired`.
    pub member_join: String,
    /// `MemberDepartRestriction`: `Open` (default for distribution groups) or `Closed`.
    pub member_depart: String,
    pub report_to_originator: bool,
    pub report_to_manager: bool,
    pub send_oof_to_originator: bool,
    /// JSON of the precanned filter conditions (`IncludedRecipients`, `ConditionalDepartment`, ...) when the filter
    /// was built from them; `None` for a custom `RecipientFilter`.
    pub precanned: Option<String>,
}

impl Group {
    pub fn is_dynamic(&self) -> bool {
        self.filter.is_some()
    }
}

#[derive(Debug, Clone, Default)]
pub struct NewGroup {
    pub name: String,
    pub address: Option<String>,
    pub display_name: String,
    pub filter: Option<String>,
    /// Defaults to `[User]`.
    pub include_kinds: Option<Vec<AccountKind>>,
    pub room_list: bool,
    pub source: Source,
    pub ad_dn: Option<String>,
    pub security: bool,
    pub precanned: Option<String>,
    /// `None`: Exchange's defaults (`Closed`, and `Open`/`Closed` for distribution/security groups).
    pub member_join: Option<String>,
    pub member_depart: Option<String>,
    pub internal_only: bool,
    pub hidden: bool,
}

/// Changes to a group; `None` leaves a field alone. Nested options set or clear the value.
#[derive(Debug, Clone, Default)]
pub struct GroupUpdate {
    pub display_name: Option<String>,
    pub address: Option<Option<String>>,
    pub filter: Option<Option<String>>,
    pub include_kinds: Option<Vec<AccountKind>>,
    pub room_list: Option<bool>,
    pub hidden: Option<bool>,
    pub internal_only: Option<bool>,
    pub name: Option<String>,
    pub member_join: Option<String>,
    pub member_depart: Option<String>,
    pub report_to_originator: Option<bool>,
    pub report_to_manager: Option<bool>,
    pub send_oof_to_originator: Option<bool>,
    pub precanned: Option<Option<String>>,
}

/// Which sender list of a group (`dir_group_sender.list`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GroupList {
    /// `AcceptMessagesOnlyFrom` / `...DLMembers`.
    Accept,
    /// `RejectMessagesFrom` / `...DLMembers`.
    Reject,
    /// `ManagedBy`.
    Owner,
}

impl GroupList {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Reject => "reject",
            Self::Owner => "owner",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        [Self::Accept, Self::Reject, Self::Owner]
            .into_iter()
            .find(|l| l.as_str() == s)
    }
}

/// A group member: an account, another group (nesting) or a contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Member {
    Account(i64),
    Group(i64),
    Contact(i64),
}

impl Member {
    fn columns(self) -> (&'static str, i64) {
        match self {
            Self::Account(id) => ("account", id),
            Self::Group(id) => ("group", id),
            Self::Contact(id) => ("contact", id),
        }
    }
    fn from_columns(kind: &str, id: i64) -> Result<Self> {
        match kind {
            "account" => Ok(Self::Account(id)),
            "group" => Ok(Self::Group(id)),
            "contact" => Ok(Self::Contact(id)),
            other => Err(Error::Invalid(format!("unknown member kind {other}"))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMember {
    pub group_id: i64,
    pub member: Member,
    pub source: Source,
}

/// An external recipient (mail contact).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub id: i64,
    pub address: String,
    pub display_name: String,
    pub hidden: bool,
    /// A mail user (`RecipientTypeDetails = MailUser`) instead of a mail contact.
    pub mail_user: bool,
    /// `Source::Ad`: the object follows AD (the directory sync owns it); `Local`: created here, never touched by the sync.
    pub source: Source,
    pub ad_guid: Option<String>,
    pub ad_dn: Option<String>,
}

type ContactRow = (
    i64,
    String,
    String,
    bool,
    bool,
    String,
    Option<String>,
    Option<String>,
);
macro_rules! contact_cols {
    () => {
        "id, address, display_name, hidden, mail_user, source, ad_guid, ad_dn"
    };
}

fn contact_of(r: ContactRow) -> Contact {
    Contact {
        id: r.0,
        address: r.1,
        display_name: r.2,
        hidden: r.3,
        mail_user: r.4,
        source: source_of(&r.5),
        ad_guid: r.6,
        ad_dn: r.7,
    }
}

// ---------------------------------------------------------------------------------------------- booking

/// `AutomateProcessing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Processing {
    /// Neither attendant nor booking engine touches meeting messages.
    None,
    /// Exchange's default for every mailbox: the Calendar Attendant places a tentative entry; a person answers.
    #[default]
    AutoUpdate,
    /// Resource mailboxes only: the Resource Booking Attendant evaluates the policy and answers.
    AutoAccept,
}

impl Processing {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::AutoUpdate => "AutoUpdate",
            Self::AutoAccept => "AutoAccept",
        }
    }
}

/// The calendar processing settings of a mailbox (`Get-CalendarProcessing` / `Set-CalendarProcessing`), with
/// Exchange's defaults and ranges. The same fields, names (snake case) and defaults as
/// `ex_cal::booking::CalendarConfiguration`; the three policy lists and `ResourceDelegates` are trustee tables
/// ([`BookingList`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BookingPolicy {
    pub automate_processing: Processing,
    pub allow_conflicts: bool,
    /// 0..=1080 days.
    pub booking_window_in_days: i32,
    pub maximum_duration_in_minutes: i32,
    pub allow_recurring_meetings: bool,
    pub enforce_scheduling_horizon: bool,
    pub schedule_only_during_work_hours: bool,
    /// 0..=100.
    pub conflict_percentage_allowed: i32,
    pub maximum_conflict_instances: i32,
    pub forward_requests_to_delegates: bool,
    pub delete_attachments: bool,
    pub delete_comments: bool,
    pub remove_private_property: bool,
    pub delete_subject: bool,
    pub disable_reminders: bool,
    pub add_organizer_to_subject: bool,
    pub delete_non_calendar_items: bool,
    pub tentative_pending_approval: bool,
    pub enable_response_details: bool,
    pub organizer_info: bool,
    pub all_request_out_of_policy: bool,
    pub all_book_in_policy: bool,
    pub all_request_in_policy: bool,
    pub add_additional_response: bool,
    pub additional_response: Option<String>,
    pub remove_old_meeting_messages: bool,
    pub add_new_requests_tentatively: bool,
    pub process_external_meeting_messages: bool,
    pub default_reminder_time: i32,
    pub remove_forwarded_meeting_notifications: bool,
    pub skip_processing: bool,
}

impl Default for BookingPolicy {
    fn default() -> Self {
        Self {
            automate_processing: Processing::AutoUpdate,
            allow_conflicts: false,
            booking_window_in_days: 180,
            maximum_duration_in_minutes: 1440,
            allow_recurring_meetings: true,
            enforce_scheduling_horizon: true,
            schedule_only_during_work_hours: false,
            conflict_percentage_allowed: 0,
            maximum_conflict_instances: 0,
            forward_requests_to_delegates: true,
            delete_attachments: true,
            delete_comments: true,
            remove_private_property: true,
            delete_subject: true,
            disable_reminders: true,
            add_organizer_to_subject: true,
            delete_non_calendar_items: true,
            tentative_pending_approval: true,
            enable_response_details: true,
            organizer_info: true,
            all_request_out_of_policy: false,
            all_book_in_policy: true,
            all_request_in_policy: false,
            add_additional_response: false,
            additional_response: None,
            remove_old_meeting_messages: true,
            add_new_requests_tentatively: true,
            process_external_meeting_messages: false,
            default_reminder_time: 15,
            remove_forwarded_meeting_notifications: false,
            skip_processing: false,
        }
    }
}

impl BookingPolicy {
    /// What `New-Mailbox -Room/-Equipment` stores: the defaults with `AutomateProcessing = AutoAccept`.
    // Resource mailboxes are provisioned with AutoAccept (ResourceCheck: only AutoAccept mailboxes are booked).
    /// The settings a new room or equipment mailbox starts with. Nothing in New-Mailbox -Room/-Equipment
    /// writes the calendar configuration, so a resource has `CalendarConfigurationSchema`'s defaults, with
    /// AutomateProcessing AutoUpdate (checked on the lab: a new room reports AutoUpdate). The admin turns on the
    /// Resource Booking Attendant with `Set-CalendarProcessing -AutomateProcessing AutoAccept`.
    pub fn for_resource() -> Self {
        Self::default()
    }

    /// The ranges of the schema.
    pub fn validate(&self) -> Result<()> {
        let range = |_name: &str, v: i32, lo: i32, hi: i32| {
            if (lo..=hi).contains(&v) {
                Ok(())
            } else {
                Err(Error::Invalid(format!(
                    "The property, ({v}), is out of range. The valid range is from {lo} to {hi}."
                )))
            }
        };
        range("BookingWindowInDays", self.booking_window_in_days, 0, 1080)?;
        range(
            "MaximumDurationInMinutes",
            self.maximum_duration_in_minutes,
            0,
            i32::MAX,
        )?;
        range(
            "ConflictPercentageAllowed",
            self.conflict_percentage_allowed,
            0,
            100,
        )?;
        range(
            "MaximumConflictInstances",
            self.maximum_conflict_instances,
            0,
            i32::MAX,
        )
    }
}

/// The trustee lists of a booking policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BookingList {
    /// Auto-accepted when otherwise within policy (`BookInPolicy`).
    Book,
    /// Need delegate approval (`RequestInPolicy`).
    Request,
    /// May request approval even for a policy violation (`RequestOutOfPolicy`).
    OutOfPolicy,
    /// Approvers (`ResourceDelegates`).
    Delegate,
}

impl BookingList {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Book => "book",
            Self::Request => "request",
            Self::OutOfPolicy => "outofpolicy",
            Self::Delegate => "delegate",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Book, Self::Request, Self::OutOfPolicy, Self::Delegate]
            .into_iter()
            .find(|l| l.as_str().eq_ignore_ascii_case(s))
    }
}

/// Change notification for directory data (`gen` is [`Store::directory_generation`] after the change).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectoryEvent {
    pub generation: i64,
}

/// Everything the directory cache needs, read in one go.
#[derive(Debug, Clone, Default)]
pub struct DirectoryDump {
    pub generation: i64,
    pub accounts: Vec<(Account, AccountProfile)>,
    pub addresses: Vec<(String, i64)>,
    pub attrs: HashMap<i64, Vec<Attr>>,
    pub groups: Vec<Group>,
    pub group_aliases: Vec<(String, i64)>,
    pub members: Vec<GroupMember>,
    /// Accepted senders (`AcceptMessagesOnlyFrom...`).
    pub group_senders: Vec<(i64, Trustee)>,
    /// Rejected senders (`RejectMessagesFrom...`).
    pub group_rejects: Vec<(i64, Trustee)>,
    /// `ManagedBy`.
    pub group_owners: Vec<(i64, Trustee)>,
    pub group_grants: Vec<GroupGrant>,
    pub group_attrs: HashMap<i64, Vec<Attr>>,
    pub contacts: Vec<Contact>,
    pub contact_attrs: HashMap<i64, Vec<Attr>>,
    pub mailbox_grants: Vec<MailboxGrant>,
    pub folder_acls: Vec<FolderAce>,
    pub folder_addresses: Vec<(String, i64)>,
    pub booking: HashMap<i64, BookingPolicy>,
    pub booking_acls: Vec<(i64, BookingList, Trustee)>,
    pub public_account: Option<i64>,
}

// ---------------------------------------------------------------------------------------------- Store

type ProfileRow = (i64, String, bool, String, Option<String>, Option<String>, bool);
macro_rules! group_cols {
    () => {
        "id, name, address, display_name, filter, include_kinds, room_list, hidden, internal_only, source, ad_dn, security, member_join, member_depart, \
         report_to_originator, report_to_manager, send_oof_to_originator, precanned"
    };
}

fn group_from(r: sqlx::sqlite::SqliteRow) -> Group {
    Group {
        id: r.get(0),
        name: r.get(1),
        address: r.get(2),
        display_name: r.get(3),
        filter: r.get(4),
        include_kinds: parse_kinds(&r.get::<String, _>(5)),
        room_list: r.get(6),
        hidden: r.get(7),
        internal_only: r.get(8),
        source: source_of(&r.get::<String, _>(9)),
        ad_dn: r.get(10),
        security: r.get(11),
        member_join: r.get(12),
        member_depart: r.get(13),
        report_to_originator: r.get(14),
        report_to_manager: r.get(15),
        send_oof_to_originator: r.get(16),
        precanned: r.get(17),
    }
}

fn parse_kinds(s: &str) -> Vec<AccountKind> {
    s.split(',').filter_map(AccountKind::parse).collect()
}

fn join_kinds(kinds: &[AccountKind]) -> String {
    kinds
        .iter()
        .map(|k| k.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

fn profile_from(r: ProfileRow) -> Result<AccountProfile> {
    Ok(AccountProfile {
        id: r.0,
        kind: kind_of(&r.1)?,
        hidden: r.2,
        source: source_of(&r.3),
        ad_guid: r.4,
        ad_dn: r.5,
        ad_disabled: r.6,
    })
}

/// Does any recipient have the address `?1`: account, alias, group, group alias, contact or public folder.
pub(crate) const ADDRESS_IN_USE: &str = "SELECT EXISTS(SELECT 1 FROM account WHERE primary_address = ?1) \
     OR EXISTS(SELECT 1 FROM account_address WHERE address = ?1) \
     OR EXISTS(SELECT 1 FROM dir_group WHERE address = ?1) \
     OR EXISTS(SELECT 1 FROM dir_group_alias WHERE address = ?1) \
     OR EXISTS(SELECT 1 FROM dir_contact WHERE address = ?1) \
     OR EXISTS(SELECT 1 FROM public_folder_address WHERE address = ?1)";

pub(crate) fn check_address(address: &str) -> Result<String> {
    let a = address.trim();
    let ok = a.len() <= 320
        && a.split_once('@')
            .is_some_and(|(l, d)| !l.is_empty() && !d.is_empty())
        && !a.chars().any(|c| c.is_whitespace() || c.is_control());
    if ok {
        Ok(a.to_owned())
    } else {
        Err(Error::Invalid(format!("not an address: {address}")))
    }
}

fn check_join(j: &str) -> Result<String> {
    ["Closed", "Open", "ApprovalRequired"]
        .into_iter()
        .find(|v| v.eq_ignore_ascii_case(j.trim()))
        .map(str::to_owned)
        .ok_or_else(|| Error::Invalid(format!("invalid MemberJoinRestriction {j}")))
}

fn check_depart(d: &str) -> Result<String> {
    ["Closed", "Open", "ApprovalRequired"]
        .into_iter()
        .find(|v| v.eq_ignore_ascii_case(d.trim()))
        .map(str::to_owned)
        .ok_or_else(|| Error::Invalid(format!("invalid MemberDepartRestriction {d}")))
}

fn check_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() || n.len() > 256 || n.chars().any(char::is_control) {
        return Err(Error::Invalid("invalid group name".into()));
    }
    Ok(n.to_owned())
}

impl Store {
    // ------------------------------------------------------------------ change counter and events

    /// Counter that moves whenever any directory table changes, also when another process changed it.
    pub async fn directory_generation(&self) -> Result<i64> {
        let v: String = sqlx::query_scalar("SELECT value FROM dir_meta WHERE key = 'gen'")
            .fetch_one(self.pool())
            .await?;
        Ok(v.parse().unwrap_or(0))
    }

    /// Events for directory changes made through this `Store` (other processes are noticed by polling
    /// [`Store::directory_generation`]). A lagged receiver should treat it as "anything changed".
    pub fn subscribe_directory(&self) -> tokio::sync::broadcast::Receiver<DirectoryEvent> {
        self.dir_events().subscribe()
    }

    /// Announces a directory change to in-process subscribers. Called by every write below.
    pub(crate) async fn dir_touched(&self) {
        if let Ok(generation) = self.directory_generation().await {
            let _ = self.dir_events().send(DirectoryEvent { generation });
        }
    }

    /// A free-form directory setting (AD sync cursor, last error, ...). Does not count as a directory change.
    pub async fn dir_meta(&self, key: &str) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT value FROM dir_meta WHERE key = ? AND key <> 'gen'")
                .bind(key)
                .fetch_optional(self.pool())
                .await?,
        )
    }

    pub async fn set_dir_meta(&self, key: &str, value: Option<&str>) -> Result<()> {
        if key == "gen" {
            return Err(Error::Invalid("reserved key".into()));
        }
        match value {
            Some(v) => sqlx::query("INSERT INTO dir_meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value")
                .bind(key)
                .bind(v)
                .execute(self.writer())
                .await?,
            None => sqlx::query("DELETE FROM dir_meta WHERE key = ?").bind(key).execute(self.writer()).await?,
        };
        Ok(())
    }

    // ------------------------------------------------------------------ addresses

    /// Is the address used by any recipient: account, alias, group, group alias, contact or public folder.
    pub async fn address_in_use(&self, address: &str) -> Result<bool> {
        let a = address.trim();
        Ok(sqlx::query_scalar(ADDRESS_IN_USE).bind(a).fetch_one(self.pool()).await?)
    }

    async fn claim_address(&self, address: &str) -> Result<String> {
        let a = check_address(address)?;
        if self.address_in_use(&a).await? {
            return Err(Error::Conflict(a));
        }
        Ok(a)
    }

    /// Removes a secondary address of an account.
    pub async fn remove_address(&self, account_id: i64, address: &str) -> Result<()> {
        let n = sqlx::query("DELETE FROM account_address WHERE account_id = ? AND address = ?")
            .bind(account_id)
            .bind(address.trim())
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.dir_touched().await;
        Ok(())
    }

    /// Makes `address` the primary address of the account; the old primary stays as a secondary address.
    pub async fn set_primary_address(&self, account_id: i64, address: &str) -> Result<()> {
        let a = check_address(address)?;
        let account = self.account(account_id).await?;
        if account.primary_address.eq_ignore_ascii_case(&a) {
            return Ok(());
        }
        let own_alias: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM account_address WHERE address = ? AND account_id = ?)",
        )
        .bind(&a)
        .bind(account_id)
        .fetch_one(self.pool())
        .await?;
        if !own_alias && self.address_in_use(&a).await? {
            return Err(Error::Conflict(a));
        }
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM account_address WHERE address = ? AND account_id = ?")
            .bind(&a)
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO account_address (address, account_id) VALUES (?, ?)")
            .bind(&account.primary_address)
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE account_all SET primary_address = ? WHERE id = ?")
            .bind(&a)
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    // ------------------------------------------------------------------ account kinds and attributes

    /// Creates a mailbox of the given kind. Shared, room and equipment mailboxes have no password; rooms and
    /// equipment get a default booking policy and a Calendar that shows limited details to everybody.
    pub async fn create_account_kind(
        &self,
        address: &str,
        display_name: &str,
        kind: AccountKind,
        password_hash: Option<&str>,
    ) -> Result<Account> {
        if kind == AccountKind::Public {
            return Err(Error::Invalid(
                "the public folder account is created with public_account()".into(),
            ));
        }
        if kind != AccountKind::User && password_hash.is_some() {
            return Err(Error::Invalid(format!(
                "a {} mailbox has no password",
                kind.as_str()
            )));
        }
        let account = self
            .create_account(address, display_name, password_hash)
            .await?;
        if kind != AccountKind::User {
            sqlx::query("UPDATE account_all SET kind = ? WHERE id = ?")
                .bind(kind.as_str())
                .bind(account.id)
                .execute(self.writer())
                .await?;
        }
        if kind.is_resource() {
            self.set_booking_policy(account.id, &BookingPolicy::for_resource())
                .await?;
            let cal = self
                .folder_by_role(account.id, FolderRole::Calendar)
                .await?;
            self.set_folder_ace(
                cal.id,
                Trustee::Default,
                folder_rights::ROLE_LIMITED_DETAILS,
            )
            .await?;
        }
        self.dir_touched().await;
        Ok(account)
    }

    pub async fn account_profile(&self, id: i64) -> Result<AccountProfile> {
        let r: Option<ProfileRow> = sqlx::query_as(
            "SELECT id, kind, hidden, source, ad_guid, ad_dn, ad_disabled FROM account WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        profile_from(r.ok_or(Error::NotFound)?)
    }

    /// Profiles of all accounts except the public-folder pseudo-account.
    pub async fn account_profiles(&self) -> Result<Vec<AccountProfile>> {
        let rows: Vec<ProfileRow> =
            sqlx::query_as("SELECT id, kind, hidden, source, ad_guid, ad_dn, ad_disabled FROM account WHERE kind <> 'archive' ORDER BY id").fetch_all(self.pool()).await?;
        rows.into_iter().map(profile_from).collect()
    }

    /// Changes the kind of a mailbox (user <-> shared <-> room <-> equipment). A kind other than `user` drops
    /// nothing, but the caller should clear the password. The public account's kind is fixed.
    pub async fn set_account_kind(&self, id: i64, kind: AccountKind) -> Result<()> {
        let current = self.account_profile(id).await?.kind;
        if current == AccountKind::Public || kind == AccountKind::Public {
            return Err(Error::Invalid(
                "the public folder account's kind is fixed".into(),
            ));
        }
        sqlx::query("UPDATE account_all SET kind = ? WHERE id = ?")
            .bind(kind.as_str())
            .bind(id)
            .execute(self.writer())
            .await?;
        if kind.is_resource() && self.booking_policy(id).await?.is_none() {
            self.set_booking_policy(id, &BookingPolicy::for_resource())
                .await?;
        }
        self.dir_touched().await;
        Ok(())
    }

    pub async fn set_account_hidden(&self, id: i64, hidden: bool) -> Result<()> {
        let n = sqlx::query("UPDATE account_all SET hidden = ? WHERE id = ? AND kind <> 'public'")
            .bind(hidden)
            .bind(id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.dir_touched().await;
        Ok(())
    }

    /// Records who owns the account (AD sync) and its AD identity.
    pub async fn set_account_source(
        &self,
        id: i64,
        source: Source,
        ad_guid: Option<&str>,
        ad_dn: Option<&str>,
    ) -> Result<()> {
        let n = sqlx::query("UPDATE account_all SET source = ?, ad_guid = ?, ad_dn = ? WHERE id = ? AND kind <> 'public'")
            .bind(source.as_str())
            .bind(ad_guid)
            .bind(ad_dn)
            .bind(id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        // A mailbox connected to an AD user again ends that user's block (`ad_without_mailbox`).
        if let Some(g) = ad_guid {
            sqlx::query("DELETE FROM ad_no_mailbox WHERE ad_guid = ?").bind(g).execute(self.writer()).await?;
        }
        self.dir_touched().await;
        Ok(())
    }

    /// Records whether the AD user of the account is disabled (AD sync).
    pub async fn set_account_ad_disabled(&self, id: i64, disabled: bool) -> Result<()> {
        let n = sqlx::query("UPDATE account_all SET ad_disabled = ? WHERE id = ? AND kind <> 'public'")
            .bind(disabled)
            .bind(id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        Ok(())
    }

    /// Whether the account follows AD and its AD user is disabled. A local account never is, whatever the column holds.
    pub async fn account_ad_disabled(&self, id: i64) -> Result<bool> {
        let v: Option<bool> = sqlx::query_scalar(
            "SELECT source = 'ad' AND ad_disabled <> 0 FROM account WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        Ok(v.unwrap_or(false))
    }

    /// Whether AD says this account may not sign in: its user is disabled, or is gone (the `ad_missing` mark the
    /// sync sets). Accounts AD does not manage are never refused here.
    // `ad_missing` is from older builds (the sync now disconnects the mailbox).
    pub async fn account_sign_in_refused(&self, id: i64) -> Result<bool> {
        let r: Option<(bool,)> = sqlx::query_as(
            "SELECT source = 'ad' AND (ad_disabled <> 0 OR EXISTS (SELECT 1 FROM account_attr \
             WHERE account_id = account.id AND name = 'ad_missing')) FROM account WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        Ok(r.is_some_and(|r| r.0))
    }

    /// The mailboxes whose AD user has this logon name (`sAMAccountName`, case-insensitive), as the AD sync last read it. The
    /// name is unique in a domain, so more than one means the synchronised users come from several.
    pub async fn accounts_by_ad_logon_name(&self, name: &str) -> Result<Vec<Account>> {
        Ok(sqlx::query_as(
            "SELECT id, primary_address, display_name, password_hash, modseq FROM account WHERE id IN (SELECT account_id \
             FROM account_attr WHERE name = 'sam_account_name' AND source = 'ad' AND value = ? COLLATE NOCASE)",
        )
        .bind(name)
        .fetch_all(self.pool())
        .await?)
    }

    /// The logon name of the mailbox's AD user, when the AD sync has read it.
    pub async fn ad_logon_name(&self, id: i64) -> Result<Option<String>> {
        self.ad_attr(id, attrs::SAM_ACCOUNT_NAME).await
    }

    /// What changes when the account's password does: the stored hash and, for an AD user (whose password only AD has), the
    /// `pwdLastSet` the sync last read. The web clients bind their sessions to it.
    pub async fn password_version(&self, account: &Account) -> Result<Option<String>> {
        Ok(match self.ad_attr(account.id, attrs::PWD_LAST_SET).await? {
            Some(set) => Some(format!("{}|{set}", account.password_hash.as_deref().unwrap_or(""))),
            None => account.password_hash.clone(),
        })
    }

    async fn ad_attr(&self, id: i64, name: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT value FROM account_attr WHERE account_id = ? AND name = ? AND source = 'ad'")
            .bind(id)
            .bind(name)
            .fetch_optional(self.pool())
            .await?)
    }

    /// Removes a mailbox with all its mail, folders, calendar and contact items, addresses, permissions and group
    /// memberships. The message files are left to the garbage collector. The public folder account cannot be removed.
    // `Remove-Mailbox` still calls this; keeping the mailbox instead is [`Store::disconnect_mailbox`] (analysis/124).
    pub async fn delete_account(&self, id: i64) -> Result<()> {
        let profile = self.account_profile(id).await?;
        if profile.kind == AccountKind::Public {
            return Err(Error::Invalid(
                "the public folder account cannot be removed".into(),
            ));
        }
        // The archive mailbox goes with its owner.
        if let Some(link) = self.archive_link(id).await? {
            self.delete_archive_account(link.archive_id).await?;
        }
        let mut tx = self.begin_write().await?;
        sqlx::query("INSERT OR REPLACE INTO blob_orphan (hash, at) SELECT DISTINCT blob, ? FROM item WHERE account_id = ? AND blob IS NOT NULL")
            .bind(Utc::now().timestamp())
            .bind(id)
            .execute(&mut *tx)
            .await?;
        crate::store::retire_account_id(&mut tx, id).await?;
        sqlx::query("DELETE FROM account_all WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        clear_forwarding_links(&mut tx, &format!("account:{id}")).await?;
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    /// When the account was made; `None` if there is no such account.
    pub async fn account_created_at(&self, id: i64) -> Result<Option<chrono::DateTime<Utc>>> {
        let r: Option<(chrono::DateTime<Utc>,)> = sqlx::query_as("SELECT created_at FROM account WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        Ok(r.map(|r| r.0))
    }

    /// Changes the display name (directory name, not a mail header).
    pub async fn set_display_name(&self, id: i64, name: &str) -> Result<()> {
        let n = sqlx::query("UPDATE account_all SET display_name = ? WHERE id = ?")
            .bind(name)
            .bind(id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.dir_touched().await;
        Ok(())
    }

    /// Sets an attribute, whoever owned it before. Single-valued attributes hold up to 1024 bytes, `x500_addresses` up to
    /// [`MAX_X500_VALUE`].
    pub async fn set_attr(
        &self,
        account_id: i64,
        name: &str,
        value: &str,
        source: Source,
    ) -> Result<()> {
        if !valid_attr_name(name) {
            return Err(Error::Invalid(format!("invalid attribute name {name}")));
        }
        if value.len() > attr_value_limit(name) {
            return Err(Error::Invalid("attribute value too long".into()));
        }
        self.account(account_id).await?;
        sqlx::query(
            "INSERT INTO account_attr (account_id, name, value, source) VALUES (?, ?, ?, ?) \
             ON CONFLICT (account_id, name) DO UPDATE SET value = excluded.value, source = excluded.source",
        )
        .bind(account_id)
        .bind(name)
        .bind(value)
        .bind(source.as_str())
        .execute(self.writer())
        .await?;
        self.dir_touched().await;
        Ok(())
    }

    /// AD sync write: sets or (with `None`) clears an attribute unless an administrator pinned it locally.
    /// Returns whether the value was applied.
    pub async fn sync_attr(
        &self,
        account_id: i64,
        name: &str,
        value: Option<&str>,
    ) -> Result<bool> {
        let existing: Option<String> =
            sqlx::query_scalar("SELECT source FROM account_attr WHERE account_id = ? AND name = ?")
                .bind(account_id)
                .bind(name)
                .fetch_optional(self.pool())
                .await?;
        if existing.as_deref().is_some_and(|s| s != "ad") {
            return Ok(false);
        }
        match value {
            Some(v) => self.set_attr(account_id, name, v, Source::Ad).await?,
            None => {
                self.unset_attr(account_id, name).await?;
            }
        }
        Ok(true)
    }

    /// Removes an attribute; returns whether it existed.
    pub async fn unset_attr(&self, account_id: i64, name: &str) -> Result<bool> {
        let n = sqlx::query("DELETE FROM account_attr WHERE account_id = ? AND name = ?")
            .bind(account_id)
            .bind(name)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n > 0 {
            self.dir_touched().await;
        }
        Ok(n > 0)
    }

    pub async fn attrs(&self, account_id: i64) -> Result<Vec<Attr>> {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT name, value, source FROM account_attr WHERE account_id = ? ORDER BY name",
        )
        .bind(account_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(name, value, s)| Attr {
                name,
                value,
                source: source_of(&s),
            })
            .collect())
    }

    // ------------------------------------------------------------------ groups

    pub async fn create_group(&self, new: NewGroup) -> Result<Group> {
        let name = check_name(&new.name)?;
        let address = match &new.address {
            Some(a) => Some(self.claim_address(a).await?),
            None => None,
        };
        if self.group_by_name(&name).await?.is_some() {
            return Err(Error::Conflict(name));
        }
        let kinds = new.include_kinds.unwrap_or_else(|| vec![AccountKind::User]);
        if kinds.is_empty() || kinds.contains(&AccountKind::Public) {
            return Err(Error::Invalid(
                "include_kinds must name user, shared, room or equipment".into(),
            ));
        }
        let display = if new.display_name.trim().is_empty() {
            name.clone()
        } else {
            new.display_name.clone()
        };
        let join = match new.member_join.as_deref() {
            Some(j) => check_join(j)?,
            None => "Closed".to_owned(),
        };
        let depart = match new.member_depart.as_deref() {
            Some(d) => check_depart(d)?,
            None if new.security => "Closed".to_owned(),
            None => "Open".to_owned(),
        };
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO dir_group (name, address, display_name, filter, include_kinds, room_list, source, ad_dn, created_at, security, member_join, member_depart, internal_only, hidden, precanned) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(&name)
        .bind(&address)
        .bind(display)
        .bind(&new.filter)
        .bind(join_kinds(&kinds))
        .bind(new.room_list)
        .bind(new.source.as_str())
        .bind(&new.ad_dn)
        .bind(Utc::now())
        .bind(new.security)
        .bind(join)
        .bind(depart)
        .bind(new.internal_only)
        .bind(new.hidden)
        .bind(&new.precanned)
        .fetch_one(self.writer())
        .await?;
        self.dir_touched().await;
        self.group(id).await
    }

    pub async fn group(&self, id: i64) -> Result<Group> {
        let r = sqlx::query(concat!(
            "SELECT ",
            group_cols!(),
            " FROM dir_group WHERE id = ?"
        ))
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        r.map(group_from).ok_or(Error::NotFound)
    }

    pub async fn group_by_name(&self, name: &str) -> Result<Option<Group>> {
        let r = sqlx::query(concat!(
            "SELECT ",
            group_cols!(),
            " FROM dir_group WHERE name = ?"
        ))
        .bind(name.trim())
        .fetch_optional(self.pool())
        .await?;
        Ok(r.map(group_from))
    }

    /// Finds a group by primary address or alias.
    pub async fn group_by_address(&self, address: &str) -> Result<Option<Group>> {
        let r = sqlx::query(concat!("SELECT ", group_cols!(), " FROM dir_group WHERE address = ?1 OR id = (SELECT group_id FROM dir_group_alias WHERE address = ?1)"))
        .bind(address.trim())
        .fetch_optional(self.pool())
        .await?;
        Ok(r.map(group_from))
    }

    pub async fn groups(&self) -> Result<Vec<Group>> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            group_cols!(),
            " FROM dir_group ORDER BY name"
        ))
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(group_from).collect())
    }

    pub async fn update_group(&self, id: i64, up: GroupUpdate) -> Result<Group> {
        let mut g = self.group(id).await?;
        let given = (up.name.is_some(), up.display_name.is_some(), up.address.is_some(), up.filter.is_some(), up.include_kinds.is_some(), up.room_list.is_some(), up.hidden.is_some(), up.internal_only.is_some(), up.member_join.is_some(), up.member_depart.is_some(), up.report_to_originator.is_some(), up.report_to_manager.is_some(), up.send_oof_to_originator.is_some(), up.precanned.is_some());
        if let Some(n) = up.display_name {
            g.display_name = n;
        }
        if let Some(a) = up.address {
            g.address = match a {
                Some(a)
                    if g.address
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(a.trim())) =>
                {
                    g.address.clone()
                }
                Some(a) => Some(self.claim_address(&a).await?),
                None => None,
            };
        }
        if let Some(f) = up.filter {
            g.filter = f;
        }
        if let Some(k) = up.include_kinds {
            if k.is_empty() || k.contains(&AccountKind::Public) {
                return Err(Error::Invalid(
                    "include_kinds must name user, shared, room or equipment".into(),
                ));
            }
            g.include_kinds = k;
        }
        g.room_list = up.room_list.unwrap_or(g.room_list);
        g.hidden = up.hidden.unwrap_or(g.hidden);
        g.internal_only = up.internal_only.unwrap_or(g.internal_only);
        if let Some(n) = up.name {
            let n = check_name(&n)?;
            if !n.eq_ignore_ascii_case(&g.name) && self.group_by_name(&n).await?.is_some() {
                return Err(Error::Conflict(n));
            }
            g.name = n;
        }
        if let Some(j) = up.member_join {
            g.member_join = check_join(&j)?;
        }
        if let Some(d) = up.member_depart {
            g.member_depart = check_depart(&d)?;
        }
        g.report_to_originator = up.report_to_originator.unwrap_or(g.report_to_originator);
        g.report_to_manager = up.report_to_manager.unwrap_or(g.report_to_manager);
        g.send_oof_to_originator = up
            .send_oof_to_originator
            .unwrap_or(g.send_oof_to_originator);
        if let Some(p) = up.precanned {
            g.precanned = p;
        }
        // Only the values given are written, so a change another writer makes to the others meanwhile stays.
        sqlx::query(
            "UPDATE dir_group SET name = CASE WHEN ? THEN ? ELSE name END, display_name = CASE WHEN ? THEN ? ELSE display_name END, address = CASE WHEN ? THEN ? ELSE address END, filter = CASE WHEN ? THEN ? ELSE filter END, include_kinds = CASE WHEN ? THEN ? ELSE include_kinds END, room_list = CASE WHEN ? THEN ? ELSE room_list END, hidden = CASE WHEN ? THEN ? ELSE hidden END, internal_only = CASE WHEN ? THEN ? ELSE internal_only END, member_join = CASE WHEN ? THEN ? ELSE member_join END, member_depart = CASE WHEN ? THEN ? ELSE member_depart END, report_to_originator = CASE WHEN ? THEN ? ELSE report_to_originator END, report_to_manager = CASE WHEN ? THEN ? ELSE report_to_manager END, send_oof_to_originator = CASE WHEN ? THEN ? ELSE send_oof_to_originator END, precanned = CASE WHEN ? THEN ? ELSE precanned END WHERE id = ?",
        )
        .bind(given.0)
        .bind(&g.name)
        .bind(given.1)
        .bind(&g.display_name)
        .bind(given.2)
        .bind(&g.address)
        .bind(given.3)
        .bind(&g.filter)
        .bind(given.4)
        .bind(join_kinds(&g.include_kinds))
        .bind(given.5)
        .bind(g.room_list)
        .bind(given.6)
        .bind(g.hidden)
        .bind(given.7)
        .bind(g.internal_only)
        .bind(given.8)
        .bind(&g.member_join)
        .bind(given.9)
        .bind(&g.member_depart)
        .bind(given.10)
        .bind(g.report_to_originator)
        .bind(given.11)
        .bind(g.report_to_manager)
        .bind(given.12)
        .bind(g.send_oof_to_originator)
        .bind(given.13)
        .bind(&g.precanned)
        .bind(id)
        .execute(self.writer())
        .await?;
        self.dir_touched().await;
        Ok(g)
    }

    /// Records the group's AD identity.
    pub async fn set_group_source(
        &self,
        id: i64,
        source: Source,
        ad_dn: Option<&str>,
    ) -> Result<()> {
        sqlx::query("UPDATE dir_group SET source = ?, ad_dn = ? WHERE id = ?")
            .bind(source.as_str())
            .bind(ad_dn)
            .bind(id)
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(())
    }

    /// Deletes a group; its memberships, permissions granted to it and aliases go with it.
    pub async fn delete_group(&self, id: i64) -> Result<()> {
        let mut tx = self.begin_write().await?;
        let n = sqlx::query("DELETE FROM dir_group WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        clear_forwarding_links(&mut tx, &format!("group:{id}")).await?;
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn add_group_alias(&self, group_id: i64, address: &str) -> Result<()> {
        self.group(group_id).await?;
        let a = self.claim_address(address).await?;
        sqlx::query("INSERT INTO dir_group_alias (address, group_id) VALUES (?, ?)")
            .bind(a)
            .bind(group_id)
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn remove_group_alias(&self, group_id: i64, address: &str) -> Result<()> {
        let n = sqlx::query("DELETE FROM dir_group_alias WHERE group_id = ? AND address = ?")
            .bind(group_id)
            .bind(address.trim())
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.dir_touched().await;
        Ok(())
    }

    pub async fn group_aliases(&self, group_id: i64) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT address FROM dir_group_alias WHERE group_id = ? ORDER BY address",
        )
        .bind(group_id)
        .fetch_all(self.pool())
        .await?)
    }

    /// Adds a member (idempotent). Nesting cycles are allowed here; expansion copes with them.
    pub async fn add_group_member(
        &self,
        group_id: i64,
        member: Member,
        source: Source,
    ) -> Result<()> {
        self.group(group_id).await?;
        self.check_member_exists(member).await?;
        let (kind, id) = member.columns();
        sqlx::query("INSERT INTO dir_group_member (group_id, member_kind, member_id, source) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING")
            .bind(group_id)
            .bind(kind)
            .bind(id)
            .bind(source.as_str())
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(())
    }

    async fn check_member_exists(&self, member: Member) -> Result<()> {
        let sql = match member {
            Member::Account(_) => "SELECT COUNT(*) FROM account WHERE id = ? AND kind <> 'public'",
            Member::Group(_) => "SELECT COUNT(*) FROM dir_group WHERE id = ?",
            Member::Contact(_) => "SELECT COUNT(*) FROM dir_contact WHERE id = ?",
        };
        let id = member.columns().1;
        let n: i64 = sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(self.pool())
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    pub async fn remove_group_member(&self, group_id: i64, member: Member) -> Result<()> {
        let (kind, id) = member.columns();
        let n = sqlx::query(
            "DELETE FROM dir_group_member WHERE group_id = ? AND member_kind = ? AND member_id = ?",
        )
        .bind(group_id)
        .bind(kind)
        .bind(id)
        .execute(self.writer())
        .await?
        .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.dir_touched().await;
        Ok(())
    }

    /// AD sync write: replaces the `ad`-sourced members of a group with `members`, keeping local ones.
    pub async fn replace_synced_members(&self, group_id: i64, members: &[Member]) -> Result<()> {
        self.group(group_id).await?;
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM dir_group_member WHERE group_id = ? AND source = 'ad'")
            .bind(group_id)
            .execute(&mut *tx)
            .await?;
        for m in members {
            let (kind, id) = m.columns();
            sqlx::query("INSERT INTO dir_group_member (group_id, member_kind, member_id, source) VALUES (?, ?, ?, 'ad') ON CONFLICT DO NOTHING")
                .bind(group_id)
                .bind(kind)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn group_members(&self, group_id: i64) -> Result<Vec<GroupMember>> {
        let rows: Vec<(i64, String, i64, String)> =
            sqlx::query_as("SELECT group_id, member_kind, member_id, source FROM dir_group_member WHERE group_id = ? ORDER BY member_kind, member_id")
                .bind(group_id)
                .fetch_all(self.pool())
                .await?;
        rows.into_iter()
            .map(|(g, k, id, s)| {
                Ok(GroupMember {
                    group_id: g,
                    member: Member::from_columns(&k, id)?,
                    source: source_of(&s),
                })
            })
            .collect()
    }

    /// Who may send to a group (empty: anyone).
    pub async fn group_senders(&self, group_id: i64) -> Result<Vec<Trustee>> {
        self.group_list(group_id, GroupList::Accept).await
    }

    pub async fn add_group_sender(&self, group_id: i64, trustee: Trustee) -> Result<()> {
        self.add_group_list(group_id, GroupList::Accept, trustee)
            .await
    }

    pub async fn remove_group_sender(&self, group_id: i64, trustee: Trustee) -> Result<()> {
        self.remove_group_list(group_id, GroupList::Accept, trustee)
            .await
    }

    /// One of the trustee lists of a group (accepted senders, rejected senders, owners).
    pub async fn group_list(&self, group_id: i64, list: GroupList) -> Result<Vec<Trustee>> {
        let rows: Vec<(String, i64)> = sqlx::query_as("SELECT trustee_kind, trustee_id FROM dir_group_sender WHERE group_id = ? AND list = ? ORDER BY 1, 2")
            .bind(group_id)
            .bind(list.as_str())
            .fetch_all(self.pool())
            .await?;
        rows.into_iter()
            .map(|(k, id)| Trustee::from_columns(&k, id))
            .collect()
    }

    /// A trustee of a group list: the permission trustees, or a mail contact or mail user.
    pub(crate) async fn checked_list_trustee(&self, t: Trustee) -> Result<(&'static str, i64)> {
        if let Trustee::Contact(id) = t {
            let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dir_contact WHERE id = ?").bind(id).fetch_one(self.pool()).await?;
            if n == 0 {
                return Err(Error::NotFound);
            }
            return Ok(t.columns());
        }
        self.checked_trustee(t, false).await
    }

    pub async fn add_group_list(
        &self,
        group_id: i64,
        list: GroupList,
        trustee: Trustee,
    ) -> Result<()> {
        self.group(group_id).await?;
        let (kind, id) = self.checked_list_trustee(trustee).await?;
        sqlx::query("INSERT INTO dir_group_sender (group_id, list, trustee_kind, trustee_id) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING")
            .bind(group_id)
            .bind(list.as_str())
            .bind(kind)
            .bind(id)
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn remove_group_list(
        &self,
        group_id: i64,
        list: GroupList,
        trustee: Trustee,
    ) -> Result<()> {
        let (kind, id) = trustee.columns();
        let n = sqlx::query("DELETE FROM dir_group_sender WHERE group_id = ? AND list = ? AND trustee_kind = ? AND trustee_id = ?")
            .bind(group_id)
            .bind(list.as_str())
            .bind(kind)
            .bind(id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.dir_touched().await;
        Ok(())
    }

    /// Replaces a whole list (`Set-DistributionGroup -ManagedBy a,b`).
    pub async fn set_group_list(
        &self,
        group_id: i64,
        list: GroupList,
        trustees: &[Trustee],
    ) -> Result<()> {
        self.group(group_id).await?;
        let mut checked = Vec::new();
        for t in trustees {
            checked.push(self.checked_list_trustee(*t).await?);
        }
        let mut tx = self.begin_write().await?;
        sqlx::query("DELETE FROM dir_group_sender WHERE group_id = ? AND list = ?")
            .bind(group_id)
            .bind(list.as_str())
            .execute(&mut *tx)
            .await?;
        for (kind, id) in checked {
            sqlx::query("INSERT INTO dir_group_sender (group_id, list, trustee_kind, trustee_id) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING")
                .bind(group_id)
                .bind(list.as_str())
                .bind(kind)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    // ------------------------------------------------------------------ group address permissions

    /// Adds rights on a group address (`SEND_AS`, `SEND_ON_BEHALF` of [`mailbox_rights`]); keeps the ones held.
    pub async fn grant_group_rights(
        &self,
        group_id: i64,
        trustee: Trustee,
        rights: u32,
    ) -> Result<()> {
        if rights == 0 || rights & !(mailbox_rights::SEND_AS | mailbox_rights::SEND_ON_BEHALF) != 0
        {
            return Err(Error::Invalid(format!("invalid group rights {rights}")));
        }
        self.group(group_id).await?;
        let (kind, id) = self.checked_trustee(trustee, false).await?;
        sqlx::query(
            "INSERT INTO group_perm (group_id, trustee_kind, trustee_id, rights) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (group_id, trustee_kind, trustee_id) DO UPDATE SET rights = rights | ?4",
        )
        .bind(group_id)
        .bind(kind)
        .bind(id)
        .bind(i64::from(rights))
        .execute(self.writer())
        .await?;
        self.dir_touched().await;
        Ok(())
    }

    /// Removes rights on a group address; returns the rights left. `NotFound` when the trustee had none.
    pub async fn revoke_group_rights(
        &self,
        group_id: i64,
        trustee: Trustee,
        rights: u32,
    ) -> Result<u32> {
        let (kind, id) = trustee.columns();
        let current: Option<i64> = sqlx::query_scalar("SELECT rights FROM group_perm WHERE group_id = ? AND trustee_kind = ? AND trustee_id = ?")
            .bind(group_id)
            .bind(kind)
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        let Some(current) = current else {
            return Err(Error::NotFound);
        };
        let left = (current as u32) & !rights;
        if left == 0 {
            sqlx::query(
                "DELETE FROM group_perm WHERE group_id = ? AND trustee_kind = ? AND trustee_id = ?",
            )
            .bind(group_id)
            .bind(kind)
            .bind(id)
            .execute(self.writer())
            .await?;
        } else {
            sqlx::query("UPDATE group_perm SET rights = ? WHERE group_id = ? AND trustee_kind = ? AND trustee_id = ?").bind(i64::from(left)).bind(group_id).bind(kind).bind(id).execute(self.writer()).await?;
        }
        self.dir_touched().await;
        Ok(left)
    }

    pub async fn group_grants(&self, group_id: i64) -> Result<Vec<GroupGrant>> {
        let rows: Vec<(i64, String, i64, i64)> = sqlx::query_as("SELECT group_id, trustee_kind, trustee_id, rights FROM group_perm WHERE group_id = ? ORDER BY 2, 3").bind(group_id).fetch_all(self.pool()).await?;
        group_grants_from(rows)
    }

    // ------------------------------------------------------------------ group, contact attributes

    /// Sets an attribute of a group (CustomAttributeN, Notes, ...).
    pub async fn set_group_attr(&self, group_id: i64, name: &str, value: &str) -> Result<()> {
        if !valid_attr_name(name) || value.len() > attr_value_limit(name) {
            return Err(Error::Invalid(format!("invalid attribute {name}")));
        }
        self.group(group_id).await?;
        sqlx::query("INSERT INTO dir_group_attr (group_id, name, value) VALUES (?, ?, ?) ON CONFLICT (group_id, name) DO UPDATE SET value = excluded.value")
            .bind(group_id)
            .bind(name)
            .bind(value)
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn unset_group_attr(&self, group_id: i64, name: &str) -> Result<bool> {
        let n = sqlx::query("DELETE FROM dir_group_attr WHERE group_id = ? AND name = ?")
            .bind(group_id)
            .bind(name)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n > 0 {
            self.dir_touched().await;
        }
        Ok(n > 0)
    }

    pub async fn group_attrs(&self, group_id: i64) -> Result<Vec<Attr>> {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT name, value, source FROM dir_group_attr WHERE group_id = ? ORDER BY name",
        )
        .bind(group_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(name, value, s)| Attr {
                name,
                value,
                source: source_of(&s),
            })
            .collect())
    }

    pub async fn set_contact_attr(&self, contact_id: i64, name: &str, value: &str) -> Result<()> {
        if !valid_attr_name(name) || value.len() > attr_value_limit(name) {
            return Err(Error::Invalid(format!("invalid attribute {name}")));
        }
        self.contact(contact_id).await?;
        sqlx::query("INSERT INTO dir_contact_attr (contact_id, name, value) VALUES (?, ?, ?) ON CONFLICT (contact_id, name) DO UPDATE SET value = excluded.value")
            .bind(contact_id)
            .bind(name)
            .bind(value)
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn unset_contact_attr(&self, contact_id: i64, name: &str) -> Result<bool> {
        let n = sqlx::query("DELETE FROM dir_contact_attr WHERE contact_id = ? AND name = ?")
            .bind(contact_id)
            .bind(name)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n > 0 {
            self.dir_touched().await;
        }
        Ok(n > 0)
    }

    pub async fn contact_attrs(&self, contact_id: i64) -> Result<Vec<Attr>> {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT name, value, source FROM dir_contact_attr WHERE contact_id = ? ORDER BY name",
        )
        .bind(contact_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(name, value, s)| Attr {
                name,
                value,
                source: source_of(&s),
            })
            .collect())
    }

    // ------------------------------------------------------------------ contacts

    pub async fn create_contact(&self, address: &str, display_name: &str) -> Result<Contact> {
        self.create_contact_kind(address, display_name, false).await
    }

    /// Creates a mail contact, or with `mail_user` a mail user (a user with an external mailbox).
    pub async fn create_contact_kind(
        &self,
        address: &str,
        display_name: &str,
        mail_user: bool,
    ) -> Result<Contact> {
        let a = self.claim_address(address).await?;
        let id: i64 = sqlx::query_scalar("INSERT INTO dir_contact (address, display_name, mail_user) VALUES (?, ?, ?) RETURNING id")
            .bind(&a)
            .bind(if display_name.trim().is_empty() { a.as_str() } else { display_name })
            .bind(mail_user)
            .fetch_one(self.writer())
            .await?;
        self.dir_touched().await;
        self.contact(id).await
    }

    pub async fn contact(&self, id: i64) -> Result<Contact> {
        let r: Option<ContactRow> = sqlx::query_as(concat!(
            "SELECT ",
            contact_cols!(),
            " FROM dir_contact WHERE id = ?"
        ))
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        r.map(contact_of).ok_or(Error::NotFound)
    }

    pub async fn contacts(&self) -> Result<Vec<Contact>> {
        let rows: Vec<ContactRow> = sqlx::query_as(concat!(
            "SELECT ",
            contact_cols!(),
            " FROM dir_contact ORDER BY address"
        ))
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().map(contact_of).collect())
    }

    /// Creates a contact or mail user that follows an AD object (the directory sync).
    pub async fn create_contact_ad(
        &self,
        address: &str,
        display_name: &str,
        mail_user: bool,
        ad_guid: Option<&str>,
        ad_dn: &str,
    ) -> Result<Contact> {
        let c = self
            .create_contact_kind(address, display_name, mail_user)
            .await?;
        self.set_contact_ad(c.id, ad_guid, ad_dn).await?;
        self.contact(c.id).await
    }

    /// Marks a contact as following an AD object (or records its new GUID / DN).
    pub async fn set_contact_ad(&self, id: i64, ad_guid: Option<&str>, ad_dn: &str) -> Result<()> {
        sqlx::query("UPDATE dir_contact SET source = 'ad', ad_guid = ?, ad_dn = ? WHERE id = ?")
            .bind(ad_guid)
            .bind(ad_dn)
            .bind(id)
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(())
    }

    /// Sets (`Some`) or removes (`None`) an attribute of a synchronised contact, unless an administrator pinned it
    /// locally; returns whether it changed.
    pub async fn sync_contact_attr(
        &self,
        contact_id: i64,
        name: &str,
        value: Option<&str>,
    ) -> Result<bool> {
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT source FROM dir_contact_attr WHERE contact_id = ? AND name = ?",
        )
        .bind(contact_id)
        .bind(name)
        .fetch_optional(self.pool())
        .await?;
        if existing.as_deref().is_some_and(|s| s != "ad") {
            return Ok(false);
        }
        match value {
            Some(v) => {
                if !valid_attr_name(name) || v.len() > attr_value_limit(name) {
                    return Err(Error::Invalid(format!("invalid attribute {name}")));
                }
                sqlx::query("INSERT INTO dir_contact_attr (contact_id, name, value, source) VALUES (?, ?, ?, 'ad') ON CONFLICT (contact_id, name) DO UPDATE SET value = excluded.value, source = 'ad'")
                    .bind(contact_id)
                    .bind(name)
                    .bind(v)
                    .execute(self.writer())
                    .await?;
                self.dir_touched().await;
            }
            None => {
                self.unset_contact_attr(contact_id, name).await?;
            }
        }
        Ok(true)
    }

    /// Changes the external address (`Set-MailContact -ExternalEmailAddress`), display name and visibility.
    pub async fn update_contact(
        &self,
        id: i64,
        address: Option<&str>,
        display_name: Option<&str>,
        hidden: Option<bool>,
    ) -> Result<Contact> {
        let mut c = self.contact(id).await?;
        if let Some(a) = address
            && !c.address.eq_ignore_ascii_case(a.trim())
        {
            c.address = self.claim_address(a).await?;
        }
        if let Some(d) = display_name {
            c.display_name = d.to_owned();
        }
        c.hidden = hidden.unwrap_or(c.hidden);
        // Only the values given are written, so a change another writer makes to the others meanwhile stays.
        sqlx::query(
            "UPDATE dir_contact SET address = CASE WHEN ? THEN ? ELSE address END, display_name = CASE WHEN ? THEN ? ELSE display_name END, \
             hidden = CASE WHEN ? THEN ? ELSE hidden END WHERE id = ?",
        )
        .bind(address.is_some())
        .bind(&c.address)
        .bind(display_name.is_some())
        .bind(&c.display_name)
        .bind(hidden.is_some())
        .bind(c.hidden)
        .bind(id)
        .execute(self.writer())
        .await?;
        self.dir_touched().await;
        Ok(c)
    }

    pub async fn delete_contact(&self, id: i64) -> Result<()> {
        let mut tx = self.begin_write().await?;
        let n = sqlx::query("DELETE FROM dir_contact WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        clear_forwarding_links(&mut tx, &format!("contact:{id}")).await?;
        // a deleted contact owns no group any more (the account and group triggers do the same for theirs)
        sqlx::query("DELETE FROM dir_group_sender WHERE trustee_kind = 'contact' AND trustee_id = ?").bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    // ------------------------------------------------------------------ permissions

    /// Validates a trustee (exists; `Default`/`Anonymous` only where allowed) and returns its columns.
    async fn checked_trustee(&self, t: Trustee, folder: bool) -> Result<(&'static str, i64)> {
        match t {
            Trustee::Account(id) => {
                let n: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM account WHERE id = ? AND kind <> 'public'",
                )
                .bind(id)
                .fetch_one(self.pool())
                .await?;
                if n == 0 {
                    return Err(Error::NotFound);
                }
            }
            Trustee::Group(id) => {
                self.group(id).await?;
            }
            // A contact owns a group (`GroupList::Owner`, see `checked_list_trustee`) and holds no permission.
            Trustee::Contact(_) => {
                return Err(Error::Invalid("a mail contact or mail user holds no permissions".into()));
            }
            Trustee::Default | Trustee::Anonymous if !folder => {
                return Err(Error::Invalid(
                    "default and anonymous apply to folders only".into(),
                ));
            }
            _ => {}
        }
        Ok(t.columns())
    }

    /// Adds mailbox rights (bits of [`mailbox_rights`]) for a trustee, keeping the ones it already has.
    /// `automap` is stored when given (default on for a new entry).
    pub async fn grant_mailbox_rights(
        &self,
        account_id: i64,
        trustee: Trustee,
        rights: u32,
        automap: Option<bool>,
    ) -> Result<()> {
        if rights == 0 || rights & !mailbox_rights::ALL_STORED != 0 {
            return Err(Error::Invalid(format!("invalid mailbox rights {rights}")));
        }
        let profile = self.account_profile(account_id).await?;
        if profile.kind == AccountKind::Public {
            return Err(Error::Invalid(
                "the public folder account has no mailbox permissions".into(),
            ));
        }
        if trustee == Trustee::Account(account_id) {
            return Err(Error::Invalid("a mailbox owner needs no grant".into()));
        }
        let (kind, id) = self.checked_trustee(trustee, false).await?;
        sqlx::query(
            "INSERT INTO mailbox_perm (account_id, trustee_kind, trustee_id, rights, automap) VALUES (?1, ?2, ?3, ?4, COALESCE(?5, 1)) \
             ON CONFLICT (account_id, trustee_kind, trustee_id) DO UPDATE SET rights = rights | ?4, automap = COALESCE(?5, automap)",
        )
        .bind(account_id)
        .bind(kind)
        .bind(id)
        .bind(i64::from(rights))
        .bind(automap)
        .execute(self.writer())
        .await?;
        self.dir_touched().await;
        Ok(())
    }

    /// Removes mailbox rights; the entry disappears when no right and no deny is left. Returns the rights now held.
    pub async fn revoke_mailbox_rights(
        &self,
        account_id: i64,
        trustee: Trustee,
        rights: u32,
    ) -> Result<u32> {
        self.revoke_mailbox_bits(account_id, trustee, rights, false)
            .await
    }

    /// Adds denied mailbox rights (`Add-MailboxPermission -Deny`). A deny wins over every allow, also the ones
    /// a group membership gives.
    pub async fn deny_mailbox_rights(
        &self,
        account_id: i64,
        trustee: Trustee,
        rights: u32,
    ) -> Result<()> {
        if rights == 0 || rights & !mailbox_rights::ALL_STORED != 0 {
            return Err(Error::Invalid(format!("invalid mailbox rights {rights}")));
        }
        if self.account_profile(account_id).await?.kind == AccountKind::Public {
            return Err(Error::Invalid(
                "the public folder account has no mailbox permissions".into(),
            ));
        }
        let (kind, id) = self.checked_trustee(trustee, false).await?;
        sqlx::query(
            "INSERT INTO mailbox_perm (account_id, trustee_kind, trustee_id, rights, automap, deny) VALUES (?1, ?2, ?3, 0, 1, ?4) \
             ON CONFLICT (account_id, trustee_kind, trustee_id) DO UPDATE SET deny = deny | ?4",
        )
        .bind(account_id)
        .bind(kind)
        .bind(id)
        .bind(i64::from(rights))
        .execute(self.writer())
        .await?;
        self.dir_touched().await;
        Ok(())
    }

    /// Removes denied rights; returns the denied rights left.
    pub async fn revoke_mailbox_deny(
        &self,
        account_id: i64,
        trustee: Trustee,
        rights: u32,
    ) -> Result<u32> {
        self.revoke_mailbox_bits(account_id, trustee, rights, true)
            .await
    }

    async fn revoke_mailbox_bits(
        &self,
        account_id: i64,
        trustee: Trustee,
        rights: u32,
        deny: bool,
    ) -> Result<u32> {
        let (kind, id) = trustee.columns();
        let current: Option<(i64, i64)> = sqlx::query_as("SELECT rights, deny FROM mailbox_perm WHERE account_id = ? AND trustee_kind = ? AND trustee_id = ?")
            .bind(account_id)
            .bind(kind)
            .bind(id)
            .fetch_optional(self.pool())
            .await?;
        let Some((allow, denied)) = current else {
            return Err(Error::NotFound);
        };
        let (allow, denied) = (allow as u32, denied as u32);
        let (allow, denied) = if deny {
            (allow, denied & !rights)
        } else {
            (allow & !rights, denied)
        };
        if allow == 0 && denied == 0 {
            sqlx::query("DELETE FROM mailbox_perm WHERE account_id = ? AND trustee_kind = ? AND trustee_id = ?").bind(account_id).bind(kind).bind(id).execute(self.writer()).await?;
        } else {
            sqlx::query("UPDATE mailbox_perm SET rights = ?, deny = ? WHERE account_id = ? AND trustee_kind = ? AND trustee_id = ?")
                .bind(i64::from(allow))
                .bind(i64::from(denied))
                .bind(account_id)
                .bind(kind)
                .bind(id)
                .execute(self.writer())
                .await?;
        }
        self.dir_touched().await;
        Ok(if deny { denied } else { allow })
    }

    pub async fn mailbox_grants(&self, account_id: i64) -> Result<Vec<MailboxGrant>> {
        let rows: Vec<(i64, String, i64, i64, bool, i64)> =
            sqlx::query_as("SELECT account_id, trustee_kind, trustee_id, rights, automap, deny FROM mailbox_perm WHERE account_id = ? ORDER BY trustee_kind, trustee_id").bind(account_id).fetch_all(self.pool()).await?;
        grants_from(rows)
    }

    /// Sets the rights of a folder ACL entry (replacing them). Rights `0` keeps an entry that grants nothing,
    /// which stops the `Default` entry applying to that trustee.
    pub async fn set_folder_ace(
        &self,
        folder_id: i64,
        trustee: Trustee,
        rights: u32,
    ) -> Result<()> {
        if rights & !folder_rights::ALL != 0 {
            return Err(Error::Invalid(format!("invalid folder rights {rights:#x}")));
        }
        self.folder_account_id(folder_id).await?;
        let (kind, id) = self.checked_trustee(trustee, true).await?;
        sqlx::query(
            "INSERT INTO folder_perm (folder_id, trustee_kind, trustee_id, rights) VALUES (?, ?, ?, ?) \
             ON CONFLICT (folder_id, trustee_kind, trustee_id) DO UPDATE SET rights = excluded.rights",
        )
        .bind(folder_id)
        .bind(kind)
        .bind(id)
        .bind(i64::from(rights))
        .execute(self.writer())
        .await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn remove_folder_ace(&self, folder_id: i64, trustee: Trustee) -> Result<()> {
        let (kind, id) = trustee.columns();
        let n = sqlx::query(
            "DELETE FROM folder_perm WHERE folder_id = ? AND trustee_kind = ? AND trustee_id = ?",
        )
        .bind(folder_id)
        .bind(kind)
        .bind(id)
        .execute(self.writer())
        .await?
        .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.dir_touched().await;
        Ok(())
    }

    pub async fn folder_acl(&self, folder_id: i64) -> Result<Vec<FolderAce>> {
        let rows: Vec<(i64, String, i64, i64)> = sqlx::query_as("SELECT folder_id, trustee_kind, trustee_id, rights FROM folder_perm WHERE folder_id = ? ORDER BY trustee_kind, trustee_id").bind(folder_id).fetch_all(self.pool()).await?;
        aces_from(rows)
    }

    /// The mailbox a folder belongs to (live folders only).
    pub async fn folder_account_id(&self, folder_id: i64) -> Result<i64> {
        sqlx::query_scalar("SELECT account_id FROM folder WHERE id = ? AND deleted = 0")
            .bind(folder_id)
            .fetch_optional(self.pool())
            .await?
            .ok_or(Error::NotFound)
    }

    // ------------------------------------------------------------------ booking policy

    pub async fn booking_policy(&self, account_id: i64) -> Result<Option<BookingPolicy>> {
        let v: Option<String> =
            sqlx::query_scalar("SELECT policy FROM booking_policy WHERE account_id = ?")
                .bind(account_id)
                .fetch_optional(self.pool())
                .await?;
        Ok(v.map(|v| serde_json::from_str(&v)).transpose()?)
    }

    pub async fn set_booking_policy(&self, account_id: i64, policy: &BookingPolicy) -> Result<()> {
        policy.validate()?;
        self.account(account_id).await?;
        sqlx::query("INSERT INTO booking_policy (account_id, policy) VALUES (?, ?) ON CONFLICT (account_id) DO UPDATE SET policy = excluded.policy")
            .bind(account_id)
            .bind(serde_json::to_string(policy)?)
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn add_booking_trustee(
        &self,
        account_id: i64,
        list: BookingList,
        trustee: Trustee,
    ) -> Result<()> {
        self.account(account_id).await?;
        let (kind, id) = self.checked_trustee(trustee, false).await?;
        sqlx::query("INSERT INTO booking_acl (account_id, list, trustee_kind, trustee_id) VALUES (?, ?, ?, ?) ON CONFLICT DO NOTHING").bind(account_id).bind(list.as_str()).bind(kind).bind(id).execute(self.writer()).await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn remove_booking_trustee(
        &self,
        account_id: i64,
        list: BookingList,
        trustee: Trustee,
    ) -> Result<()> {
        let (kind, id) = trustee.columns();
        let n = sqlx::query("DELETE FROM booking_acl WHERE account_id = ? AND list = ? AND trustee_kind = ? AND trustee_id = ?").bind(account_id).bind(list.as_str()).bind(kind).bind(id).execute(self.writer()).await?.rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.dir_touched().await;
        Ok(())
    }

    pub async fn booking_trustees(
        &self,
        account_id: i64,
        list: BookingList,
    ) -> Result<Vec<Trustee>> {
        let rows: Vec<(String, i64)> = sqlx::query_as("SELECT trustee_kind, trustee_id FROM booking_acl WHERE account_id = ? AND list = ? ORDER BY 1, 2").bind(account_id).bind(list.as_str()).fetch_all(self.pool()).await?;
        rows.into_iter()
            .map(|(k, id)| Trustee::from_columns(&k, id))
            .collect()
    }

    // ------------------------------------------------------------------ public folders

    /// The id of the public folder pseudo-account, if it exists yet.
    pub async fn public_account_id(&self) -> Result<Option<i64>> {
        Ok(
            sqlx::query_scalar("SELECT id FROM account WHERE kind = 'public'")
                .fetch_optional(self.pool())
                .await?,
        )
    }

    /// The hidden pseudo-account that holds the public folder tree, created on first use. It has only a
    /// root, the `IPM_SUBTREE` folder (role `msgfolderroot`) and the internal MAPI folders; no Inbox, no Calendar.
    pub async fn public_account(&self) -> Result<Account> {
        if let Some(id) = self.public_account_id().await? {
            return self.account(id).await;
        }
        let mut tx = self.begin_write().await?;
        let inserted: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "INSERT INTO account_all (id, primary_address, display_name, password_hash, created_at, kind, hidden) \
             VALUES ({}, ?, 'Public Folders', NULL, ?, 'public', 1) ON CONFLICT DO NOTHING RETURNING id",
            crate::store::NEXT_ACCOUNT_ID,
        )))
        .bind(PUBLIC_ACCOUNT_ADDRESS)
        .bind(Utc::now())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(id) = inserted else {
            drop(tx);
            return match self.public_account_id().await? {
                Some(id) => self.account(id).await,
                None => Err(Error::Conflict(PUBLIC_ACCOUNT_ADDRESS.into())),
            };
        };
        let (root_name, root_class) = FolderRole::Root.defaults();
        let root = store::insert_folder(
            &mut tx,
            id,
            None,
            root_name,
            root_class,
            Some(FolderRole::Root),
        )
        .await?;
        let subtree = store::insert_folder(
            &mut tx,
            id,
            Some(root),
            PUBLIC_ROOT_NAME,
            "IPF.Note",
            Some(FolderRole::MsgFolderRoot),
        )
        .await?;
        // The root of the hierarchy (IPM_SUBTREE) gives Default the Author role and Anonymous none; new
        // folders take their permissions from their parent, so without these nobody could open them.
        for (t, r) in [(Trustee::Default, folder_rights::ROLE_AUTHOR), (Trustee::Anonymous, folder_rights::ROLE_NONE)] {
            let (kind, trustee) = t.columns();
            sqlx::query("INSERT INTO folder_perm (folder_id, trustee_kind, trustee_id, rights) VALUES (?, ?, ?, ?)")
                .bind(subtree)
                .bind(kind)
                .bind(trustee)
                .bind(i64::from(r))
                .execute(&mut *tx)
                .await?;
        }
        crate::mapi::ensure_special_folders_tx(&mut tx, id).await?;
        tx.commit().await?;
        self.dir_touched().await;
        self.account(id).await
    }

    /// The folder every top-level public folder hangs under (`IPM_SUBTREE`).
    pub async fn public_root(&self) -> Result<Folder> {
        let acct = self.public_account().await?;
        self.folder_by_role(acct.id, FolderRole::MsgFolderRoot)
            .await
    }

    /// Removes the public folder pseudo-account with its tree (`Remove-Mailbox -PublicFolder` of the hierarchy mailbox).
    /// The next use of public folders creates it again, unprovisioned.
    pub async fn delete_public_account(&self) -> Result<()> {
        let Some(id) = self.public_account_id().await? else { return Ok(()) };
        let mut tx = self.begin_write().await?;
        sqlx::query("INSERT OR REPLACE INTO blob_orphan (hash, at) SELECT DISTINCT blob, ? FROM item WHERE account_id = ? AND blob IS NOT NULL")
            .bind(Utc::now().timestamp())
            .bind(id)
            .execute(&mut *tx)
            .await?;
        crate::store::retire_account_id(&mut tx, id).await?;
        sqlx::query("DELETE FROM account_all WHERE id = ? AND kind = 'public'").bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    /// Creates a public folder under `parent_id` (a folder of the public account). Like Exchange 2016, the new
    /// folder starts with a copy of its parent's ACL.
    pub async fn create_public_folder(
        &self,
        parent_id: i64,
        name: &str,
        folder_class: &str,
    ) -> Result<Folder> {
        let acct = self.public_account().await?;
        let folder = self
            .create_folder(acct.id, parent_id, name, folder_class)
            .await?;
        for ace in self.folder_acl(parent_id).await? {
            self.set_folder_ace(folder.id, ace.trustee, ace.rights)
                .await?;
        }
        self.inherit_pf_limits(parent_id, folder.id).await?;
        Ok(folder)
    }

    /// A folder a client creates (or copies) below `parent_id`. In the public folders it takes the parent's permissions
    /// and limits, and the creator owns it.
    pub async fn create_client_folder(
        &self,
        account_id: i64,
        parent_id: i64,
        name: &str,
        folder_class: &str,
        creator: i64,
    ) -> Result<Folder> {
        if self.public_account_id().await? != Some(account_id) {
            return self.create_folder(account_id, parent_id, name, folder_class).await;
        }
        let folder = self.create_public_folder(parent_id, name, folder_class).await?;
        self.set_folder_ace(folder.id, Trustee::Account(creator), folder_rights::ROLE_OWNER).await?;
        Ok(folder)
    }

    /// Brings a deleted folder back, empty, under its old id: the row `row` or the one imported with the SourceKey
    /// `src_key`. `None`: no such deleted folder.
    // CreateFolder makes one with the id of the SourceKey (lab: the next download lists it, with the same id).
    #[allow(clippy::too_many_arguments)]
    pub async fn revive_client_folder(
        &self,
        account_id: i64,
        row: Option<i64>,
        src_key: &[u8],
        parent_id: i64,
        name: &str,
        folder_class: &str,
        creator: i64,
    ) -> Result<Option<Folder>> {
        let mut tx = self.begin_write().await?;
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM folder WHERE account_id = ? AND deleted = 1 AND special IS NULL AND role IS NULL \
             AND (id = ? OR src_key = ?) ORDER BY modseq DESC LIMIT 1",
        )
        .bind(account_id)
        .bind(row)
        .bind(src_key)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(id) = found else { return Ok(None) };
        let siblings: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM folder WHERE account_id = ? AND parent_id = ? AND deleted = 0 AND display_name = ? COLLATE NOCASE",
        )
        .bind(account_id)
        .bind(parent_id)
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        if siblings > 0 {
            return Err(Error::Conflict(name.to_owned()));
        }
        let modseq = crate::store::next_modseq(&mut tx, account_id).await?;
        // A new folder: nothing of what the deleted one had (its permissions went with the deletion).
        for sql in ["DELETE FROM folder_prop WHERE folder_id = ?", "DELETE FROM rule WHERE folder_id = ?"] {
            sqlx::query(sql).bind(id).execute(&mut *tx).await?;
        }
        sqlx::query(
            "UPDATE folder SET deleted = 0, hidden = 0, parent_id = ?, display_name = ?, folder_class = ?, modseq = ?, \
             src_key = NULL, chg_key = NULL, pcl = NULL, ics_cn = 0 WHERE id = ?",
        )
        .bind(parent_id)
        .bind(name)
        .bind(folder_class)
        .bind(modseq)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        crate::events::folder_created(&mut tx, id).await?;
        tx.commit().await?;
        if self.public_account_id().await? == Some(account_id) {
            self.set_folder_ace(id, Trustee::Account(creator), folder_rights::ROLE_OWNER).await?;
        }
        self.notify(account_id, None, modseq);
        self.folder(account_id, id).await.map(Some)
    }

    /// Gives a public folder an SMTP address: mail to it is delivered into the folder.
    pub async fn add_public_folder_address(&self, folder_id: i64, address: &str) -> Result<()> {
        let acct = self.public_account().await?;
        let folder = self.folder(acct.id, folder_id).await?;
        if folder.role().is_some() || folder.special.is_some() {
            return Err(Error::Invalid(
                "only a public folder can be mail-enabled".into(),
            ));
        }
        let a = self.claim_address(address).await?;
        sqlx::query("INSERT INTO public_folder_address (address, folder_id) VALUES (?, ?)")
            .bind(a)
            .bind(folder_id)
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(())
    }

    pub async fn remove_public_folder_address(&self, address: &str) -> Result<()> {
        let n = sqlx::query("DELETE FROM public_folder_address WHERE address = ?")
            .bind(address.trim())
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        self.dir_touched().await;
        Ok(())
    }

    /// Replaces the addresses of a mail-enabled public folder in one transaction: `primary` and `others` are what it
    /// has afterwards, except that an address added since `known` was read stays. An address another recipient has is
    /// refused (`Error::Conflict`) and nothing changes.
    pub async fn set_public_folder_addresses(&self, folder_id: i64, primary: &str, others: &[String], known: &[String]) -> Result<()> {
        let acct = self.public_account().await?;
        self.folder(acct.id, folder_id).await?;
        let primary = check_address(primary)?;
        let mut wanted = vec![primary.clone()];
        for a in others {
            let a = check_address(a)?;
            if !wanted.iter().any(|w| w.eq_ignore_ascii_case(&a)) {
                wanted.push(a);
            }
        }
        let mut tx = self.begin_write().await?;
        let now: Vec<String> = sqlx::query_scalar("SELECT address FROM public_folder_address WHERE folder_id = ?")
            .bind(folder_id)
            .fetch_all(&mut *tx)
            .await?;
        for a in &now {
            let gone = !wanted.iter().any(|w| w.eq_ignore_ascii_case(a));
            if gone && known.iter().any(|k| k.eq_ignore_ascii_case(a)) {
                sqlx::query("DELETE FROM public_folder_address WHERE address = ?").bind(a).execute(&mut *tx).await?;
            }
        }
        for a in &wanted {
            if now.iter().any(|x| x.eq_ignore_ascii_case(a)) {
                continue;
            }
            if sqlx::query_scalar::<_, bool>(ADDRESS_IN_USE).bind(a).fetch_one(&mut *tx).await? {
                return Err(Error::Conflict(a.clone()));
            }
            sqlx::query("INSERT INTO public_folder_address (address, folder_id) VALUES (?, ?)")
                .bind(a)
                .bind(folder_id)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("UPDATE public_folder_address SET is_primary = (address = ?1) WHERE folder_id = ?2")
            .bind(&primary)
            .bind(folder_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    /// The display name stored for a mail-enabled public folder's recipient; `None` when none was stored.
    pub async fn public_folder_display_name(&self, folder_id: i64) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT display_name FROM public_folder_mail WHERE folder_id = ?")
            .bind(folder_id)
            .fetch_optional(self.pool())
            .await?)
    }

    /// Stores (or with `None` forgets) the display name of a mail-enabled public folder's recipient.
    pub async fn set_public_folder_display_name(&self, folder_id: i64, name: Option<&str>) -> Result<()> {
        match name {
            Some(n) => sqlx::query("INSERT OR REPLACE INTO public_folder_mail (folder_id, display_name) VALUES (?, ?)").bind(folder_id).bind(n),
            None => sqlx::query("DELETE FROM public_folder_mail WHERE folder_id = ?").bind(folder_id),
        }
        .execute(self.writer())
        .await?;
        Ok(())
    }

    pub async fn public_folder_addresses(&self, folder_id: i64) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT address FROM public_folder_address WHERE folder_id = ? ORDER BY is_primary DESC, address",
        )
        .bind(folder_id)
        .fetch_all(self.pool())
        .await?)
    }

    /// The `(account_id, folder_id)` an address delivers to.
    pub async fn public_folder_by_address(&self, address: &str) -> Result<Option<(i64, i64)>> {
        Ok(sqlx::query_as("SELECT f.account_id, f.id FROM public_folder_address a JOIN folder f ON f.id = a.folder_id WHERE a.address = ? AND f.deleted = 0").bind(address.trim()).fetch_optional(self.pool()).await?)
    }

    // ------------------------------------------------------------------ bulk read for the cache

    /// Reads the whole directory consistently enough for a cache: one generation read before the data, so a
    /// concurrent change makes the next poll see a newer generation and reload.
    pub async fn directory_dump(&self) -> Result<DirectoryDump> {
        let mut d = DirectoryDump {
            generation: self.directory_generation().await?,
            ..Default::default()
        };
        let profiles = self.account_profiles().await?;
        let mut accounts = self.accounts().await?;
        // The public folder mailbox is a directory object (recipient type PublicFolderMailbox).
        if let Some(id) = self.public_account_id().await? {
            accounts.push(self.account(id).await?);
        }
        let by_id: HashMap<i64, Account> = accounts.into_iter().map(|a| (a.id, a)).collect();
        for p in profiles {
            if let Some(a) = by_id.get(&p.id) {
                d.accounts.push((a.clone(), p));
            }
        }
        d.addresses =
            sqlx::query_as("SELECT address, account_id FROM account_address ORDER BY address")
                .fetch_all(self.pool())
                .await?;
        let attr_rows: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT account_id, name, value, source FROM account_attr ORDER BY account_id, name",
        )
        .fetch_all(self.pool())
        .await?;
        for (id, name, value, s) in attr_rows {
            d.attrs.entry(id).or_default().push(Attr {
                name,
                value,
                source: source_of(&s),
            });
        }
        d.groups = self.groups().await?;
        d.group_aliases = sqlx::query_as("SELECT address, group_id FROM dir_group_alias")
            .fetch_all(self.pool())
            .await?;
        let m: Vec<(i64, String, i64, String)> =
            sqlx::query_as("SELECT group_id, member_kind, member_id, source FROM dir_group_member")
                .fetch_all(self.pool())
                .await?;
        for (g, k, id, s) in m {
            d.members.push(GroupMember {
                group_id: g,
                member: Member::from_columns(&k, id)?,
                source: source_of(&s),
            });
        }
        let s: Vec<(i64, String, String, i64)> =
            sqlx::query_as("SELECT group_id, list, trustee_kind, trustee_id FROM dir_group_sender")
                .fetch_all(self.pool())
                .await?;
        for (g, list, k, id) in s {
            let t = Trustee::from_columns(&k, id)?;
            match GroupList::parse(&list) {
                Some(GroupList::Accept) => d.group_senders.push((g, t)),
                Some(GroupList::Reject) => d.group_rejects.push((g, t)),
                Some(GroupList::Owner) => d.group_owners.push((g, t)),
                None => {}
            }
        }
        let gg: Vec<(i64, String, i64, i64)> =
            sqlx::query_as("SELECT group_id, trustee_kind, trustee_id, rights FROM group_perm")
                .fetch_all(self.pool())
                .await?;
        d.group_grants = group_grants_from(gg)?;
        let ga: Vec<(i64, String, String, String)> = sqlx::query_as(
            "SELECT group_id, name, value, source FROM dir_group_attr ORDER BY group_id, name",
        )
        .fetch_all(self.pool())
        .await?;
        for (id, name, value, s) in ga {
            d.group_attrs.entry(id).or_default().push(Attr {
                name,
                value,
                source: source_of(&s),
            });
        }
        let ca: Vec<(i64, String, String, String)> = sqlx::query_as("SELECT contact_id, name, value, source FROM dir_contact_attr ORDER BY contact_id, name").fetch_all(self.pool()).await?;
        for (id, name, value, s) in ca {
            d.contact_attrs.entry(id).or_default().push(Attr {
                name,
                value,
                source: source_of(&s),
            });
        }
        d.contacts = self.contacts().await?;
        let g: Vec<(i64, String, i64, i64, bool, i64)> = sqlx::query_as(
            "SELECT account_id, trustee_kind, trustee_id, rights, automap, deny FROM mailbox_perm",
        )
        .fetch_all(self.pool())
        .await?;
        d.mailbox_grants = grants_from(g)?;
        let f: Vec<(i64, String, i64, i64)> =
            sqlx::query_as("SELECT folder_id, trustee_kind, trustee_id, rights FROM folder_perm")
                .fetch_all(self.pool())
                .await?;
        d.folder_acls = aces_from(f)?;
        d.folder_addresses = sqlx::query_as("SELECT address, folder_id FROM public_folder_address ORDER BY folder_id, is_primary DESC, address")
            .fetch_all(self.pool())
            .await?;
        let b: Vec<(i64, String)> = sqlx::query("SELECT account_id, policy FROM booking_policy")
            .map(|r: sqlx::sqlite::SqliteRow| (r.get(0), r.get(1)))
            .fetch_all(self.pool())
            .await?;
        for (id, json) in b {
            match serde_json::from_str(&json) {
                Ok(p) => {
                    d.booking.insert(id, p);
                }
                Err(_) => {
                    d.booking.insert(id, BookingPolicy::default());
                }
            }
        }
        let l: Vec<(i64, String, String, i64)> =
            sqlx::query_as("SELECT account_id, list, trustee_kind, trustee_id FROM booking_acl")
                .fetch_all(self.pool())
                .await?;
        for (acc, list, k, id) in l {
            if let Some(list) = BookingList::parse(&list) {
                d.booking_acls
                    .push((acc, list, Trustee::from_columns(&k, id)?));
            }
        }
        d.public_account = self.public_account_id().await?;
        Ok(d)
    }

    /// Looks up the owning mailbox of many folders at once (cache fill).
    pub async fn folder_owners(&self, folder_ids: &[i64]) -> Result<HashMap<i64, i64>> {
        let mut out = HashMap::new();
        for chunk in folder_ids.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql =
                format!("SELECT id, account_id FROM folder WHERE deleted = 0 AND id IN ({marks})");
            let mut q = sqlx::query_as::<Sqlite, (i64, i64)>(sqlx::AssertSqlSafe(sql));
            for id in chunk {
                q = q.bind(id);
            }
            out.extend(q.fetch_all(self.pool()).await?);
        }
        Ok(out)
    }
}

fn grants_from(rows: Vec<(i64, String, i64, i64, bool, i64)>) -> Result<Vec<MailboxGrant>> {
    rows.into_iter()
        .map(|(account_id, k, id, rights, automap, deny)| {
            Ok(MailboxGrant {
                account_id,
                trustee: Trustee::from_columns(&k, id)?,
                rights: rights as u32,
                automap,
                deny: deny as u32,
            })
        })
        .collect()
}

fn group_grants_from(rows: Vec<(i64, String, i64, i64)>) -> Result<Vec<GroupGrant>> {
    rows.into_iter()
        .map(|(group_id, k, id, rights)| {
            Ok(GroupGrant {
                group_id,
                trustee: Trustee::from_columns(&k, id)?,
                rights: rights as u32,
            })
        })
        .collect()
}

fn aces_from(rows: Vec<(i64, String, i64, i64)>) -> Result<Vec<FolderAce>> {
    rows.into_iter()
        .map(|(folder_id, k, id, rights)| {
            Ok(FolderAce {
                folder_id,
                trustee: Trustee::from_columns(&k, id)?,
                rights: rights as u32,
            })
        })
        .collect()
}

/// Removes every mailbox's `ForwardingAddress` (`forwarding_address` attribute) that names a removed recipient, as
/// AD drops the linked `altRecipient` value with its target; ids may be reused, so a stale reference would otherwise
/// forward to a new recipient.
async fn clear_forwarding_links(tx: &mut sqlx::SqliteConnection, reference: &str) -> Result<()> {
    sqlx::query("DELETE FROM account_attr WHERE name = 'forwarding_address' AND value = ?")
        .bind(reference)
        .execute(&mut *tx)
        .await?;
    Ok(())
}
