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

/// The store never takes a larger message.
pub const STORE_MAX_MESSAGE_SIZE: u64 = 1 << 30;

/// What one mailbox may send and receive, in bytes: its own limit, else the organization's, never more than the
/// store's 1 GB (so never unlimited).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageSizes {
    pub send: u64,
    pub receive: u64,
}

impl MessageSizes {
    pub fn new(own: MailboxLimits, org: &crate::transport::config::TransportConfig) -> Self {
        let clamp = |own: Option<u64>, org: Option<u64>| own.or(org).unwrap_or(STORE_MAX_MESSAGE_SIZE).min(STORE_MAX_MESSAGE_SIZE);
        Self { send: clamp(own.max_send, org.max_send_size), receive: clamp(own.max_receive, org.max_receive_size) }
    }

    /// `MailboxInfo.MaxMessageSize`, what a message saved in the mailbox may have: the larger of the two.
    pub fn message(self) -> u64 {
        self.send.max(self.receive)
    }

    pub async fn load(store: &ex_store::Store, own: MailboxLimits) -> ex_store::Result<Self> {
        Ok(Self::new(own, &crate::transport::config::load(store).await?))
    }
}

impl crate::Snapshot {
    /// The limits of a mailbox; all `None` for an unknown one.
    pub fn mailbox_limits(&self, account: i64) -> MailboxLimits {
        self.account(account).map(|a| MailboxLimits::from_attrs(&a.attrs)).unwrap_or_default()
    }
}
