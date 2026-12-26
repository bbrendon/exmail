//! The message size and recipient limits of one mailbox (`Set-Mailbox -MaxSendSize -MaxReceiveSize -RecipientLimits`),
//! kept as account attributes. No attribute: the organization's (or connector's) limit applies, as before.
//!

use std::collections::BTreeMap;

/// Attribute names; sizes are bytes.
pub const MAX_SEND: &str = "limits.max_send_size";
pub const MAX_RECEIVE: &str = "limits.max_receive_size";
pub const RECIPIENTS: &str = "limits.recipients";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MailboxLimits {
    pub max_send: Option<u64>,
    pub max_receive: Option<u64>,
    pub recipients: Option<u32>,
}

impl MailboxLimits {
    pub fn from_attrs(attrs: &BTreeMap<String, String>) -> Self {
        Self {
            max_send: attrs.get(MAX_SEND).and_then(|v| v.parse().ok()),
            max_receive: attrs.get(MAX_RECEIVE).and_then(|v| v.parse().ok()),
            recipients: attrs.get(RECIPIENTS).and_then(|v| v.parse().ok()),
        }
    }
}

impl crate::Snapshot {
    /// The limits of a mailbox; all `None` for an unknown one.
    pub fn mailbox_limits(&self, account: i64) -> MailboxLimits {
        self.account(account).map(|a| MailboxLimits::from_attrs(&a.attrs)).unwrap_or_default()
    }
}
