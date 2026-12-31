use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Account {
    pub id: i64,
    pub primary_address: String,
    pub display_name: String,
    pub password_hash: Option<String>,
    pub modseq: i64,
}

/// Well-known folders, created for every mailbox like Exchange does at mailbox creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FolderRole {
    /// Hidden root of the mailbox (EWS `root`, MAPI root folder).
    Root,
    /// "Top of Information Store" (EWS `msgfolderroot`): parent of all visible folders.
    MsgFolderRoot,
    Inbox,
    Drafts,
    SentItems,
    DeletedItems,
    JunkEmail,
    Outbox,
    Archive,
    Calendar,
    Contacts,
    Tasks,
    Notes,
    Journal,
    ConversationHistory,
}

impl FolderRole {
    /// The EWS DistinguishedFolderId name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::MsgFolderRoot => "msgfolderroot",
            Self::Inbox => "inbox",
            Self::Drafts => "drafts",
            Self::SentItems => "sentitems",
            Self::DeletedItems => "deleteditems",
            Self::JunkEmail => "junkemail",
            Self::Outbox => "outbox",
            Self::Archive => "archive",
            Self::Calendar => "calendar",
            Self::Contacts => "contacts",
            Self::Tasks => "tasks",
            Self::Notes => "notes",
            Self::Journal => "journal",
            Self::ConversationHistory => "conversationhistory",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|r| r.as_str().eq_ignore_ascii_case(s))
    }

    pub const ALL: [FolderRole; 15] = [
        Self::Root,
        Self::MsgFolderRoot,
        Self::Inbox,
        Self::Drafts,
        Self::SentItems,
        Self::DeletedItems,
        Self::JunkEmail,
        Self::Outbox,
        Self::Archive,
        Self::Calendar,
        Self::Contacts,
        Self::Tasks,
        Self::Notes,
        Self::Journal,
        Self::ConversationHistory,
    ];

    /// Default (English) display name and folder class.
    pub fn defaults(self) -> (&'static str, &'static str) {
        match self {
            Self::Root => ("Root", "IPF.Note"),
            Self::MsgFolderRoot => ("Top of Information Store", "IPF.Note"),
            Self::Inbox => ("Inbox", "IPF.Note"),
            Self::Drafts => ("Drafts", "IPF.Note"),
            Self::SentItems => ("Sent Items", "IPF.Note"),
            Self::DeletedItems => ("Deleted Items", "IPF.Note"),
            Self::JunkEmail => ("Junk Email", "IPF.Note"),
            Self::Outbox => ("Outbox", "IPF.Note"),
            Self::Archive => ("Archive", "IPF.Note"),
            Self::Calendar => ("Calendar", "IPF.Appointment"),
            Self::Contacts => ("Contacts", "IPF.Contact"),
            Self::Tasks => ("Tasks", "IPF.Task"),
            Self::Notes => ("Notes", "IPF.StickyNote"),
            Self::Journal => ("Journal", "IPF.Journal"),
            Self::ConversationHistory => ("Conversation History", "IPF.Note"),
        }
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Folder {
    pub id: i64,
    pub account_id: i64,
    pub parent_id: Option<i64>,
    pub display_name: String,
    pub folder_class: String,
    #[sqlx(try_from = "Option<String>")]
    pub role: RoleColumn,
    pub uid_validity: i64,
    pub uid_next: i64,
    pub modseq: i64,
    pub deleted: bool,
    /// Hidden from clients (internal folders).
    pub hidden: bool,
    /// Internal folder kind (`commonviews`, `finder`, `syncissues`, ...), `None` for mail folders.
    /// Special folders are always hidden; only MAPI lists them.
    pub special: Option<String>,
}

/// Wrapper so the `role` column decodes straight into `Option<FolderRole>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleColumn(pub Option<FolderRole>);

impl TryFrom<Option<String>> for RoleColumn {
    type Error = String;
    fn try_from(v: Option<String>) -> Result<Self, String> {
        match v {
            None => Ok(Self(None)),
            Some(s) => FolderRole::parse(&s)
                .map(|r| Self(Some(r)))
                .ok_or_else(|| format!("unknown folder role {s}")),
        }
    }
}

impl Folder {
    pub fn role(&self) -> Option<FolderRole> {
        self.role.0
    }

    /// Whether a MAPI client lists the folder: the visible ones, the internal ones, and Conversation History (the lab has it
    /// visible once a client has logged on; the other protocols keep it hidden until a client creates it).
    pub fn visible_to_mapi(&self) -> bool {
        !self.hidden
            || self.special.is_some()
            || self.role() == Some(FolderRole::ConversationHistory)
    }

    /// Whether EWS lists the folder (FindFolder, SyncFolderHierarchy): the visible ones and the internal folders Exchange has in a
    /// fresh mailbox ([`crate::EWS_LISTED_SPECIALS`]); IMAP and ActiveSync never list an internal folder.
    pub fn listed_by_ews(&self) -> bool {
        !self.is_search()
            && (!self.hidden
                || self
                    .special
                    .as_deref()
                    .is_some_and(crate::special_listed_by_ews))
    }

    /// A search folder (MS-OXCFOLD): its contents come from its search criteria.
    pub fn is_search(&self) -> bool {
        self.special.as_deref() == Some(crate::SEARCH_SPECIAL)
    }

    /// One of the internal folders only MAPI lists (Views, Finder, Recoverable Items, ...): not a search folder a user made.
    pub fn is_internal(&self) -> bool {
        self.special.is_some() && !self.is_search()
    }

    /// A folder a client may not delete: one with a role, or an internal one that is not a folder Outlook creates itself.
    /// Outlook, is a regular folder to the store and can be deleted.
    pub fn is_protected(&self) -> bool {
        self.role().is_some()
            || (self.is_internal()
                && !matches!(
                    self.special.as_deref(),
                    Some("syncissues" | "conflicts" | "localfailures" | "serverfailures")
                ))
    }
}

/// Message flags, mirroring IMAP system flags (and the matching MAPI/EAS read/flag state).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Flags(pub i64);

impl Flags {
    pub const SEEN: Flags = Flags(1);
    pub const ANSWERED: Flags = Flags(2);
    pub const FLAGGED: Flags = Flags(4);
    pub const DELETED: Flags = Flags(8);
    pub const DRAFT: Flags = Flags(16);
    pub const FORWARDED: Flags = Flags(32);
    /// Folder-associated item (MAPI FAI): invisible to every protocol except MAPI.
    pub const ASSOCIATED: Flags = Flags(64);
    /// The sender asked for a read receipt that has not been answered yet (Exchange `MailFlags.NeedsReadNotification`).
    /// Set on delivery by ex-smtp, cleared when the receipt is sent or suppressed. Invisible to every protocol.
    pub const READ_RECEIPT_PENDING: Flags = Flags(1 << 12);
    /// The sender asked for a notification if the message is deleted unread (`MailFlags.NeedsNotReadNotification`).
    pub const NOT_READ_RECEIPT_PENDING: Flags = Flags(1 << 13);
    /// The follow-up flag is complete: `PidTagFlagStatus` 1 (`FlagStatus.Complete`). `FLAGGED` is off then, as in Exchange
    /// where IMAP4 shows `\Flagged` only for `FlagStatus.Flagged`. Invisible to IMAP; the details (`FlagCompleteTime`,
    /// task properties) are in the MAPI overlay (see `followup.rs`).
    pub const FLAG_COMPLETE: Flags = Flags(1 << 14);
    /// The message is pinned: its `PidTagRenewTime` (overlay) is `Util.PinnedItemValue` (see `pin.rs`). Kept in the index so a list
    /// can put the pinned messages first without reading the overlay. Invisible to IMAP.
    pub const PINNED: Flags = Flags(1 << 15);
    /// The state bits a client's own flag list does not carry (IMAP4 `STORE FLAGS` replaces only what IMAP4 shows).
    pub const HIDDEN_STATE: Flags = Flags(Flags::FLAG_COMPLETE.0 | Flags::PINNED.0);

    pub fn contains(self, other: Flags) -> bool {
        self.0 & other.0 == other.0
    }
    pub fn with(self, other: Flags) -> Flags {
        Flags(self.0 | other.0)
    }
    pub fn without(self, other: Flags) -> Flags {
        Flags(self.0 & !other.0)
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Item {
    pub id: i64,
    pub account_id: i64,
    pub folder_id: i64,
    pub uid: i64,
    pub item_class: String,
    pub subject: String,
    pub from_addr: String,
    pub to_addrs: String,
    pub message_id: Option<String>,
    pub sent_at: Option<DateTime<Utc>>,
    pub received_at: DateTime<Utc>,
    pub size: i64,
    #[sqlx(try_from = "i64")]
    pub flags: Flags,
    #[sqlx(json)]
    pub keywords: Vec<String>,
    pub blob: Option<String>,
    #[sqlx(json)]
    pub props: serde_json::Value,
    /// Last change of any kind.
    pub modseq: i64,
    /// When the item entered its current folder (insert, copy or move). `created_modseq > since`
    /// means "added" for sync; otherwise `modseq > since` means "changed".
    pub created_modseq: i64,
    /// `PidTagConversationId` stamped at delivery: `conversation::id(subject)`. `None` until the backfill reaches a
    /// row written before the column existed; readers then hash the subject themselves.
    pub conv_id: Option<Vec<u8>>,
    /// `PidTagConversationIndex` stamped at delivery (`conversation::index`). `None` for rows written before the
    /// column existed; readers fall back to the `Thread-Index` header or a new index.
    pub conv_index: Option<Vec<u8>>,
}

/// Key of `Item::props` that marks a message appended over IMAP (`ItemSchema.ImapInternalDate` exists).
pub(crate) const IMAP_INTERNAL_DATE: &str = "imapInternalDate";

impl Item {
    /// Whether the item carries `ImapInternalDate`: the lab shows it in UTC (`+0000`) where `ReceivedTime` is in the server zone.
    pub fn has_imap_internal_date(&self) -> bool {
        self.props
            .get(IMAP_INTERNAL_DATE)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }
}

impl From<i64> for Flags {
    fn from(v: i64) -> Self {
        Flags(v)
    }
}

/// A non-MIME item (appointment, contact, task) or a MIME message with caller-supplied summary fields.
#[derive(Debug, Clone, Default)]
pub struct NewItem {
    pub item_class: String,
    pub subject: String,
    pub props: serde_json::Value,
    pub flags: Flags,
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Tombstone {
    pub item_id: i64,
    pub folder_id: i64,
    pub uid: i64,
    pub modseq: i64,
    /// The removed item's delivery time. ActiveSync orders a change batch by delivery time, newest first
    /// so a removal keeps the time the
    /// item was delivered.
    pub received_at: DateTime<Utc>,
    /// `Item::created_modseq` of the removed item (0 for tombstones written before the column existed).
    pub created_modseq: i64,
}


/// Item counts of a folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderCounts {
    pub total: i64,
    pub unread: i64,
    /// Total size in bytes.
    pub size: i64,
}

/// What changed in a folder after a given modseq.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    /// Items added or modified (current state).
    pub changed: Vec<Item>,
    /// Items removed from the folder (deleted or moved out).
    pub removed: Vec<Tombstone>,
    /// The mailbox modseq the caller should remember for the next call.
    pub modseq: i64,
}
