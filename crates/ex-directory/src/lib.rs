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
pub mod password;
pub mod activesync;
mod cache;
pub mod culture_formats;
pub mod htmlfilter;
pub mod calendar;
pub mod casmailbox;
pub mod oauth;
mod objprops;
pub mod opath;
pub mod popimap;
pub mod mailboxlimits;
pub mod mailtip;
pub mod mobilepolicy;
pub mod ldap_filter;
pub mod mrm;
pub mod moderation;
pub mod props;
pub mod rbac;
pub mod rbac_data;
pub mod rbac_model;
pub mod rbac_query;
pub mod recipient_type;
mod resolve;
pub mod retention;
pub mod texthtml;
pub mod shell;
mod snapshot;
pub mod transport;

pub use access::{BookingStanding, Contribution, FolderAccess, FolderReason, MailboxAccess};
pub use cache::{Directory, Error, Options, Result};
pub use objprops::{PropContext, normalize_dn, organizational_unit};
pub use opath::{Expr, OpathError};
pub use resolve::{
    Categorized, Delivery, FailureReason, GalEntry, GalKind, HistoryRecord, HistoryType, MessageState,
    Recipient, RecipientFailure, Redirect, Refusal, SendPermission, Sender, SenderContext, RestrictionSender, TargetRef,
    normalize_address,
};
pub use snapshot::{AccountInfo, CONTACT_SMTP_ALIASES, Expansion, Facts, Snapshot, Target};

/// A count limit, repeated on the value a save is about to store: only a save that adds is refused.
pub(crate) fn within(before: usize, after: usize, most: usize, refusal: impl FnOnce() -> String) -> ex_store::Result<()> {
    if after > most && after > before {
        return Err(ex_store::Error::Refused(refusal()));
    }
    Ok(())
}

/// Leaves one default in a list a save is about to store: where two writers each made one, the one of this writer
/// (`mine`, which saves last) stays.
pub(crate) fn single_default<T>(all: &mut [T], mine: Option<&str>, id: impl Fn(&T) -> &str, flag: impl Fn(&mut T) -> &mut bool) {
    let Some(mine) = mine else { return };
    let mut count = 0;
    let mut kept = false;
    for o in all.iter_mut() {
        if *flag(o) {
            count += 1;
            kept |= id(o) == mine;
        }
    }
    if count < 2 || !kept {
        return;
    }
    for o in all.iter_mut() {
        if id(o) != mine {
            *flag(o) = false;
        }
    }
}
