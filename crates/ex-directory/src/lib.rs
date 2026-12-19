//! Directory resolution on top of `ex-store`: group expansion (nested, cycle-safe, dynamic), effective
//! permissions through direct and group grants, recipient resolution by address, booking standing, and a
//! cache that follows store changes. The [`shell`] module is the Exchange Management Shell of `exmail` (`exmail New-Mailbox ...`).
//!
//! Design: `analysis/60-collaboration-plan.md`.
//!
//! ```ignore
//! let dir = Directory::new(store);
//! let snap = dir.snapshot().await?;            // cheap Arc, consistent view for one decision
//! snap.resolve("help@example.com");            // Mailbox / Group / PublicFolder / Contact
//! snap.route(&["sales@example.com"]);          // who gets a copy
//! snap.can_send_as(user_id, help_id);
//! snap.folder_access(Some(user_id), mailbox_id, folder_id, role).has(folder_rights::READ_ANY);
//! ```

/// Mailbox attribute (`true`/`false`, default false): keep a copy of mail sent *as* a shared mailbox in that
/// mailbox's Sent Items.
pub const MESSAGE_COPY_FOR_SENT_AS: &str = "message_copy_for_sent_as_enabled";
/// Like [`MESSAGE_COPY_FOR_SENT_AS`] for mail sent on behalf of the mailbox (`MessageCopyForSendOnBehalfEnabled`).
pub const MESSAGE_COPY_FOR_SEND_ON_BEHALF: &str = "message_copy_for_send_on_behalf_enabled";

mod access;
pub mod activesync;
mod cache;
pub mod calendar;
pub mod oauth;
pub mod opath;
pub mod popimap;
pub mod mrm;
pub mod props;
pub mod rbac;
pub mod recipient_type;
mod resolve;
pub mod retention;
pub mod shell;
mod snapshot;
pub mod transport;

pub use access::{BookingStanding, Contribution, FolderAccess, FolderReason, MailboxAccess};
pub use cache::{Directory, Error, Options, Result};
pub use opath::{Expr, OpathError};
pub use resolve::{
    Categorized, Delivery, FailureReason, GalEntry, GalKind, HistoryRecord, HistoryType, MessageState,
    Recipient, RecipientFailure, Redirect, Refusal, SendPermission, Sender, SenderContext, TargetRef,
    normalize_address,
};
pub use snapshot::{AccountInfo, CONTACT_SMTP_ALIASES, Expansion, Facts, Snapshot, Target};
