//! Server objects a client holds handles to (MS-OXCROPS "server object handle table").

use crate::mimeview::Att;
use crate::props::PropTag;
use crate::pv::PropMap;
use crate::table::TableObj;
use crate::view::{ItemView, Recip};

/// Largest stream a client may build (bodies and attachments); beyond this writes fail with `ecTooBig`.
pub const MAX_STREAM: usize = 128 * 1024 * 1024;
/// Most recipients and attachments per message.
pub const MAX_RECIPIENTS: usize = 10_000;
pub const MAX_ATTACHMENTS: usize = 1024;

pub enum Obj {
    Logon { logon_id: u8 },
    Folder(FolderObj),
    Message(Box<MsgObj>),
    Attachment(AttObj),
    Stream(StreamObj),
    Table(Box<TableObj>),
    Notify,
    /// A FastTransfer source: ICS download context, copy operation, or a transfer state stream.
    Source(Box<crate::rop_ics::FxSource>),
    /// An ICS upload context (RopSynchronizationOpenCollector).
    Collector(Box<crate::rop_ics::Collector>),
    /// A FastTransfer destination (RopFastTransferDestinationConfigure).
    Dest(Box<crate::rop_ics_up::FxDest>),
}

/// What an ICS upload says about the message being imported (RopSynchronizationImportMessageChange).
#[derive(Debug, Clone)]
pub struct ImportInfo {
    pub src_key: Vec<u8>,
    pub chg_key: Vec<u8>,
    pub pcl: Vec<u8>,
    /// Handle of the upload context the import belongs to.
    pub collector: u32,
    /// PidTagLastModificationTime of the client's version (a FILETIME).
    pub time: u64,
    /// ImportMessageChangeFlag_FailOnConflict.
    pub fail_on_conflict: bool,
    /// The message the upload changes, and the change number it was compared at.
    pub compared: Option<(i64, i64)>,
}

pub struct FolderObj {
    pub id: i64,
}

/// An open or new message with the edits not yet saved.
pub struct MsgObj {
    pub folder: i64,
    /// `None` until the first save of a new message.
    pub item: Option<ItemView>,
    /// Message class of a new message (before the first save) or after SetProperties of PR_MESSAGE_CLASS.
    pub class: String,
    pub associated: bool,
    /// Property values set since the last save, by id.
    pub pending: PropMap,
    /// Property ids deleted since the last save.
    pub deleted: Vec<u16>,
    pub recips: Vec<Recip>,
    pub recips_dirty: bool,
    pub atts: Vec<(u32, Att, PropMap)>,
    pub atts_dirty: bool,
    pub next_attach: u32,
    pub read_only: bool,
    /// Opened with `ReadOnly` access (a write fails with ecError; lab), as opposed to read-only for lack of rights.
    pub ro_mode: bool,
    /// Set for messages created through ICS import: the identity the client gave them.
    pub import: Option<ImportInfo>,
    /// Emptied by an upload of the message ([`crate::rop_msg::scrub`]): it has what the client has written since.
    pub scrubbed: bool,
    /// For the embedded message of an attachment: the handle of the message it belongs to and the attachment number.
    pub embedded_of: Option<(u32, u32)>,
    /// The properties of the embedded messages a client wrote for attachments of this message, by attachment number.
    pub embedded: std::collections::HashMap<u32, PropMap>,
    /// The recipient columns of this open message: none when it is
    /// opened or created, then the columns of the client's last ModifyRecipients. OpenMessage, ReloadCachedInformation
    /// and ReadRecipients answer with them.
    pub recip_cols: Vec<crate::props::PropTag>,
}

impl MsgObj {
    pub fn is_dirty(&self) -> bool {
        !self.pending.is_empty() || !self.deleted.is_empty() || self.recips_dirty || self.atts_dirty || self.item.is_none()
    }
}

pub struct AttObj {
    /// Handle of the message the attachment belongs to.
    pub msg: u32,
    pub num: u32,
}

pub struct StreamObj {
    /// Handle of the object the stream reads from and commits to.
    pub owner: u32,
    pub tag: PropTag,
    /// Attachment number when the owner is an attachment of a message (`owner` is then the message).
    pub attach: Option<u32>,
    pub buf: Vec<u8>,
    pub pos: usize,
    pub writable: bool,
    pub dirty: bool,
}
