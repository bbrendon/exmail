//! What the assistants need from the server around them: the store, the directory and the mail transport.
//! `ex-smtp` implements [`Host`] over its directory snapshot and `submit`; tests can implement it over a bare
//! store. The trait keeps this crate free of the transport (which calls the assistants at delivery).

use ex_cal::booking::CalendarConfiguration;
use ex_store::{AccountKind, Store};
use std::{future::Future, pin::Pin};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A mailbox as the directory knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxInfo {
    pub id: i64,
    /// Primary SMTP address.
    pub address: String,
    pub aliases: Vec<String>,
    pub display_name: String,
    pub kind: AccountKind,
}

impl MailboxInfo {
    /// Primary address and aliases.
    pub fn addresses(&self) -> Vec<String> {
        std::iter::once(self.address.clone()).chain(self.aliases.iter().cloned()).collect()
    }
    pub fn owns(&self, address: &str) -> bool {
        self.address.eq_ignore_ascii_case(address.trim()) || self.aliases.iter().any(|a| a.eq_ignore_ascii_case(address.trim()))
    }
    pub fn is_resource(&self) -> bool {
        self.kind.is_resource()
    }
}

/// What a requester may do with a resource (the three booking policy lists, `AllBookInPolicy` and friends
/// already folded in).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Standing {
    pub may_book: bool,
    pub may_request: bool,
    pub may_request_out_of_policy: bool,
}

/// A distribution list as the Calendar Repair Assistant's `AttendeeExtractor` sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistributionList {
    /// Stable identity of the list (what `ADObjectId` is for the recipient); also accepted by
    /// [`Host::distribution_list`], so a nested list without an address can be named.
    pub key: String,
    /// The direct members: the address of a mailbox or contact, or the `key` of a nested list.
    pub members: Vec<String>,
    /// A Microsoft 365 group (`ADGroup.IsUnifiedGroup`): it is not expanded.
    pub unified_group: bool,
}

pub trait Host: Send + Sync {
    fn store(&self) -> &Store;
    /// Name of this server (for generated Message-IDs).
    fn hostname(&self) -> &str;
    fn mailbox(&self, id: i64) -> Option<MailboxInfo>;
    fn mailbox_for_address(&self, address: &str) -> Option<MailboxInfo>;
    /// The calendar processing settings of a mailbox (`Get-CalendarProcessing`); `None` only when there is no such
    /// mailbox. A server implements this over `ex_directory::Snapshot::calendar_configuration`, which has the
    /// defaults of a mailbox without stored settings (`AutoUpdate` for a new room, as in Exchange).
    fn calendar_configuration(&self, id: i64) -> Option<CalendarConfiguration>;
    /// The mailboxes `ResourceDelegates` of a resource names.
    fn delegates(&self, resource: i64) -> Vec<i64>;
    /// What `requester` (None: not a mailbox of this organization) may do with `resource`.
    fn standing(&self, requester: Option<i64>, resource: i64) -> Standing;
    /// Submits a message as `acting` (the transport applies the send-as / send-on-behalf rules to its From) to
    /// the recipients (all recipients of the headers when empty).
    fn send<'a>(&'a self, acting: i64, raw: Vec<u8>, recipients: Vec<String>) -> BoxFut<'a, Result<(), String>>;
    /// The distribution list an address (or a [`DistributionList::key`]) names, `None` for anything else.
    /// The default is a server without lists.
    fn distribution_list(&self, _address_or_key: &str) -> Option<DistributionList> {
        None
    }
    /// The default accepted domain (the domain of the Microsoft Exchange recipient that is the `Sender` of
    /// repair messages). `None`: the host name.
    fn default_domain(&self) -> Option<String> {
        None
    }
}
