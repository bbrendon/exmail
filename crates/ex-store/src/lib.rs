//! Mailbox storage: accounts, folders, items and per-mailbox change tracking (modseq).
//!
//! Every mutation takes the next `modseq` of the mailbox and stamps the changed row with it; deletions and
//! moves leave tombstones. Sync protocols (ActiveSync, EWS SyncFolderItems, IMAP CONDSTORE, MAPI ICS) all
//! work from "what changed after modseq N".

pub mod accepted_domains;
pub mod adfs;
mod vdir;
pub use vdir::{VDIR_URL_PATHS, VdirSide, VdirUrls, parse_vdir_url};
pub mod mailtips;
mod app_password;
pub use app_password::{AppPasswordRow, AppProtocol};
mod blob;
pub mod antiphish;
pub mod conversation;
pub mod msgsize;
pub mod mime_class;
pub use calwindow::CALENDAR_WINDOW_SQL;
pub use convindex::{ConvHead, ConvView};
mod delivered_to;
pub use delivered_to::DuplicateScope;
mod directory;
pub mod acme;
pub mod dkim;
mod disconnected;
pub use disconnected::{Disconnect, DisconnectedMailbox};
mod error;
pub mod events;
#[doc(hidden)]
pub mod fixture;
mod ics;
pub mod last_verb;
pub mod followup;
pub mod photo;
pub mod assoc;
mod mapi;
mod mapi_perm;
mod oab;
pub use mailtips::MailTipsOrg;
pub use adfs::{AdfsConfig, AdfsState, MAPI_DEFAULT_IIS_METHODS, OwaVdirAuth};
pub use oab::OabInfo;
mod oauth;
pub use oauth::{AUTH_POLICY_PROTOCOLS, AuthPolicyRec, AuthServerRec, OAuthOrgRec, RsaKeyRec};
mod model;
pub mod quota;
#[macro_use]
mod store;
pub mod conv_action;
pub mod pin;
pub mod mrm;
pub mod activity;
pub mod archive;
pub use archive::{ArchiveLink, ARCHIVE_NAME_ATTR, ARCHIVE_QUOTA_ATTR, ARCHIVE_WARNING_QUOTA_ATTR};
pub mod calendar_log;
mod calwindow;
mod convindex;
mod listindex;
pub use listindex::{ListFacts, ListQuery, ListRow};
mod listing;
pub mod focused;
mod per_user;
pub mod pflimits;

/// `MaxSendSize` and `MaxReceiveSize` of a new organization's transport configuration, in bytes.
pub const DEFAULT_ORG_MESSAGE_SIZE: u64 = 10 * 1024 * 1024;
mod receive_folder;
mod recoverable;
mod rmw;
mod rmw_records;
pub use rmw_records::AttrOwner;
pub use rmw::{Loaded, Shape, merge};
mod rules;
mod versions;
mod search;
mod textindex;
pub use textindex::{IndexProgress, IndexTerm, IndexText};
mod working_hours;
mod writer;
pub use writer::apart;
pub mod userconfig;

pub use blob::{BlobStore, Compression};
pub use directory::{
    AccountKind, AccountProfile, Attr, BookingList, BookingPolicy, Contact, DirectoryDump,
    DirectoryEvent, FolderAce, Group, GroupGrant, GroupList, GroupMember, GroupUpdate,
    MailboxGrant, Member, NewGroup, PUBLIC_ACCOUNT_ADDRESS, PUBLIC_ROOT_NAME, Processing, Source,
    Trustee, attrs, folder_rights, mailbox_rights, valid_attr_name,
};
pub use error::{Error, Result};
pub use ics::{IcsFolder, IcsItem, IcsLite, IcsMeta, IcsSnapshot, ItemTimes};
pub use listing::{ChangeCursor, ChangesPage, ImapCounts, ImapOtherRow, ImapRow};
pub use assoc::{ASSOCIATED_CONTENT_KEY, AssociatedAttachment, AssociatedContent, AssociatedRecipient, associated_content};
pub use mapi::{
    DEMAND_FOLDERS, EWS_LISTED_SPECIALS, FAI_COUNTS_SQL, MessageUpdate, NAMED_ID_FIRST, NAMED_ID_LAST,
    NamedPropKey, NewMessage, PEOPLE_DISTINGUISHED, PropBlob, SPECIAL_FOLDERS, special_attr_hidden,
    special_listed_by_ews,
};
pub use model::{
    Account, Changes, Flags, Folder, FolderCounts, FolderRole, Item, NewItem, Tombstone,
};
pub use per_user::PerUserForeign;
pub use quota::{
    DatabaseDefaults, EffectiveQuotas, Limit, MailboxQuotas, QuotaKind, QuotaMessageClass,
    StorageLimitStatus, Usage, format_size, quota_message,
};
pub use receive_folder::ReceiveFolderEntry;
pub use recoverable::{Hold, DumpsterFolder, DumpsterItem, PurgeStats};
pub use rules::RuleRow;
pub use search::{SEARCH_SPECIAL, SearchCriteria, state as search_state};
pub use store::{ChangeEvent, Durability, GcStats, ITEM_ROWS_LOADED, Store, StoreOptions};
pub use working_hours::{
    WORK_HOURS_CLASS, WorkHoursZone, WorkingHours, ZoneTransition, days as work_days,
};
