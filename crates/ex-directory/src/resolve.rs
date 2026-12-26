//! Recipient resolution by address, delivery expansion, delivery restrictions, address lists.

use crate::shell::selfservice::FORWARDING_ADDRESS;
use crate::snapshot::{AccountInfo, Snapshot, Target, key};
use ex_store::{AccountKind, Group, Member, Trustee, attrs};
use std::collections::{BTreeMap, BTreeSet};

/// What an SMTP address belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    /// A mailbox of any kind (user, shared, room, equipment).
    Mailbox(AccountInfo),
    Group(Group),
    /// A mail-enabled public folder: `folder_id` lives in the public pseudo-account.
    PublicFolder {
        folder_id: i64,
        address: String,
    },
    /// An external contact.
    Contact {
        id: i64,
        address: String,
        display_name: String,
    },
}

impl Recipient {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Recipient::Mailbox(a) => a.kind.as_str(),
            Recipient::Group(g) if g.is_dynamic() => "dynamic-group",
            Recipient::Group(g) if g.room_list => "room-list",
            Recipient::Group(_) => "group",
            Recipient::PublicFolder { .. } => "public-folder",
            Recipient::Contact { .. } => "contact",
        }
    }
}

/// Where a message to a set of addresses goes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delivery {
    /// Mailboxes that get a copy (each once, however many ways they were reached), ascending.
    pub accounts: Vec<i64>,
    /// Public folders (of the public pseudo-account) that get a copy.
    pub folders: Vec<i64>,
    /// External addresses (contacts, and every address that is not ours), lower-cased, first spelling kept.
    pub external: Vec<String>,
    /// Groups that were expanded on the way.
    pub groups: Vec<i64>,
}

/// The sender as the categorizer sees it. Exchange resolves the P1 sender address in the directory whether or
/// not the connection is authenticated (the accept lists of a group work on the resolved sender), while
/// "require sender authentication" looks at the connection only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SenderContext {
    /// The mailbox the sender address belongs to, if it belongs to one.
    pub account: Option<i64>,
    pub authenticated: bool,
    /// What delivery restrictions compare with their lists.
    pub check: RestrictionSender,
}

/// The sender of a delivery restriction check. Exchange compares the directory object of the P2 sender (the `Sender`
/// header, else `From`), found by any of its proxy addresses, whether or not the submission was authenticated
/// (`Categorizer.Sender.P2Address` / `SenderSchema`, `DeliveryRestriction.CheckRestriction`: `sender.ObjectId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestrictionSender {
    /// The mailbox of [`SenderContext::account`].
    #[default]
    Account,
    /// The recipient the P2 sender address resolved to, if it is one.
    Resolved(Option<Target>),
    /// No check: a journal report or a privileged sender (`DeliveryRestriction.CheckRestriction`,
    /// `AcceptedJournalReport`, `AcceptedPrivilegedSender`).
    Exempt,
}

/// Why one recipient (a group or a public folder) was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureReason {
    /// Group set to "require sender authentication" and the sender is not authenticated (5.7.133).
    GroupRequiresAuthentication,
    /// The group accepts mail from certain senders only and this is not one (5.7.124).
    GroupRestricted,
    /// The sender may not create items in the mail-enabled public folder (5.7.13).
    PublicFolderDenied,
    /// The sender is on the group's `RejectMessagesFrom` list (5.7.121).
    GroupRejectedSender,
    MailboxRequiresAuthentication,
    MailboxRestricted,
    MailboxRejectedSender,
    /// The sender is in a group on the group's `RejectMessagesFromDLMembers` list (5.7.122).
    GroupRejectedSenderGroup,
    /// The mailbox's `ForwardingAddress` leads back to it (5.4.6).
    ForwardingLoop,
    /// The mailbox forwards (without keeping a copy) to a recipient without a usable address (5.2.14).
    ForwardingTargetNotFound,
}

impl FailureReason {
    /// A delivery restriction of the recipient (group sender lists, public folder permission), as opposed to a
    /// fault in the directory's forwarding setup that only the categorizer finds.
    pub fn is_restriction(self) -> bool {
        !matches!(self, FailureReason::ForwardingLoop | FailureReason::ForwardingTargetNotFound)
    }
}

/// How a recipient was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryType {
    /// Through a group.
    Expanded,
    /// Through a mailbox's `ForwardingAddress` (the mailbox keeps no copy).
    Forwarded,
    /// Through a mailbox's `ForwardingAddress` with `DeliverToMailboxAndForward`.
    DeliveredAndForwarded,
}

/// One step of a recipient's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRecord {
    pub kind: HistoryType,
    pub address: String,
}

/// Is `address` in the history? `Some(reportable)`: reportable when every record up to and including it is
/// `Forwarded`.
fn history_contains(history: &[HistoryRecord], address: &str) -> Option<bool> {
    let mut reportable = true;
    for r in history {
        reportable &= r.kind == HistoryType::Forwarded;
        if r.address.eq_ignore_ascii_case(address) {
            return Some(reportable);
        }
    }
    None
}

/// Resolver state a message carries from an earlier categorizer pass (in-process only: Exchange keeps it in the
/// `X-MS-Exchange-Organization-History` and `-Recipient-Redirection-Handled` headers, which the header firewall
/// strips from anything that arrives from outside).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageState {
    /// The message history (`ResolverMessage.History`).
    pub history: Vec<HistoryRecord>,
    /// The forwarding of mailboxes was handled already (`ResolverMessage.RedirectHandled`).
    pub redirect_handled: bool,
    /// Recipients a moderator approved for this message: moderation does not hold them again.
    /// Header `X-MS-Exchange-Organization-Approval-Approved` (`RestrictedItem.ShouldSkipModerationBasedOnMessage`),
    /// kept in process here so that no header from the network can claim an approval.
    pub approved: Vec<String>,
}

/// A mailbox the categorizer forwarded through its `ForwardingAddress`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    pub account: i64,
    /// The address the mailbox was reached under.
    pub original: String,
    /// The primary (or external) address of the forwarding target.
    pub target: String,
    /// The mailbox keeps its own copy.
    pub deliver_and_forward: bool,
}

/// The stored value of a mailbox's `ForwardingAddress`: a reference to a directory object (`<kind>:<id>`), so a
/// rename or an address change of the target does not break it, as the AD link of `altRecipient` does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetRef(pub Target);

impl TargetRef {
    pub fn parse(s: &str) -> Option<TargetRef> {
        let (kind, id) = s.split_once(':')?;
        let id: i64 = id.trim().parse().ok()?;
        Some(TargetRef(match kind {
            "account" => Target::Account(id),
            "group" => Target::Group(id),
            "contact" => Target::Contact(id),
            "folder" => Target::PublicFolder(id),
            _ => return None,
        }))
    }
}

impl std::fmt::Display for TargetRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Target::Account(id) => write!(f, "account:{id}"),
            Target::Group(id) => write!(f, "group:{id}"),
            Target::Contact(id) => write!(f, "contact:{id}"),
            Target::PublicFolder(id) => write!(f, "folder:{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipientFailure {
    /// The group or folder address that refused.
    pub address: String,
    pub reason: FailureReason,
}

/// The result of resolving a message's recipients like the transport categorizer does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Categorized {
    /// Where copies go (groups expanded, one copy per mailbox however often it was reached; `external` holds
    /// contacts' addresses only).
    pub delivery: Delivery,
    /// Addresses the directory does not know (the caller decides: ours -> not found, otherwise remote).
    pub unresolved: Vec<String>,
    pub failures: Vec<RecipientFailure>,
    /// Mailboxes forwarded through their `ForwardingAddress`, in the order the categorizer met them.
    pub redirects: Vec<Redirect>,
    /// The history of the mailboxes in `delivery.accounts` that were reached through a group or a forwarding.
    pub histories: BTreeMap<i64, Vec<HistoryRecord>>,
    /// Mailboxes that keep their copy after forwarding it (`DeliverToMailboxAndForward`): their copy is marked
    /// handled, so a later pass does not forward it again.
    pub redirect_handled: Vec<i64>,
    /// The address each mailbox in `delivery.accounts` was reached under (the RCPT address or the primary address).
    pub emails: BTreeMap<i64, String>,
    /// Recipients held for a moderator's approval: not delivered (a group is not expanded), the transport starts the
    /// approval for each.
    pub moderated: Vec<crate::moderation::Moderated>,
    /// The groups expanded and the members each gave (the address each was reached under), in the order met.
    pub expansions: Vec<(String, Vec<String>)>,
}

/// How a user may use a mailbox's address as the From of a message submitted through the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendPermission {
    /// One of the user's own addresses.
    Own,
    /// SendAs: the From stays as it is.
    SendAs,
    /// Only SendOnBehalf: the Sender header names the user.
    SendOnBehalf,
    Denied,
}

/// Who sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender {
    /// An authenticated mailbox of this organisation.
    Account(i64),
    /// Anybody else.
    External,
}

/// Why a group refuses a sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("the group accepts mail from inside the organisation only")]
    InternalOnly,
    #[error("the sender is not allowed to send to this group")]
    SenderNotAllowed,
    #[error("the group rejects messages from this sender")]
    SenderRejected,
    #[error("the group rejects messages from members of a group the sender is in")]
    SenderGroupRejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GalKind {
    Mailbox(AccountKind),
    Group { room_list: bool, dynamic: bool },
    PublicFolder,
    Contact,
}

/// One entry of the global address list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalEntry {
    pub kind: GalKind,
    pub display_name: String,
    pub address: String,
}

pub fn normalize_address(address: &str) -> &str {
    let a = address.trim();
    match a.get(..5) {
        Some(p) if p.eq_ignore_ascii_case("smtp:") => a[5..].trim(),
        _ => a,
    }
}

impl Snapshot {
    /// Finds the object an address belongs to (primary or alias, case-insensitive; an `smtp:` prefix is ignored).
    pub fn resolve(&self, address: &str) -> Option<Recipient> {
        let a = normalize_address(address);
        Some(match *self.index.get(&key(a))? {
            Target::Account(id) => Recipient::Mailbox(self.accounts.get(&id)?.clone()),
            Target::Group(id) => Recipient::Group(self.groups.get(&id)?.group.clone()),
            Target::Contact(id) => {
                let c = self.contacts.get(&id)?;
                Recipient::Contact {
                    id,
                    address: c.address.clone(),
                    display_name: c.display_name.clone(),
                }
            }
            Target::PublicFolder(folder_id) => Recipient::PublicFolder {
                folder_id,
                address: a.to_owned(),
            },
        })
    }

    /// Finds the recipient whose `x500:` proxy address is `dn`: the legacyExchangeDN of the old organisation, which
    /// Exchange keeps as an x500 proxy address after a move and resolves like any address.
    pub fn resolve_x500(&self, dn: &str) -> Option<Recipient> {
        let dn = dn.trim();
        if !dn.starts_with('/') {
            return None;
        }
        let a = format!("x500:{dn}");
        Some(match *self.index.get(&key(&a))? {
            Target::Account(id) => Recipient::Mailbox(self.accounts.get(&id)?.clone()),
            Target::Group(id) => Recipient::Group(self.groups.get(&id)?.group.clone()),
            Target::Contact(id) => {
                let c = self.contacts.get(&id)?;
                Recipient::Contact {
                    display_name: c.display_name.clone(),
                    id,
                    address: c.address.clone(),
                }
            }
            _ => return None,
        })
    }

    /// The recipient a legacyExchangeDN names: the DN exmail derives for an address (primary or alias), else an
    /// `x500:` proxy address equal to it (case-insensitive), as Exchange's recipient lookup by `LegacyExchangeDN`.
    pub fn resolve_legacy_dn(&self, dn: &str) -> Option<Recipient> {
        let dn = dn.trim();
        let same = |addr: &str| ex_core::ids::legacy_dn(addr).eq_ignore_ascii_case(dn);
        if let Some(a) = self.accounts().find(|a| {
            a.kind != AccountKind::Public && (same(&a.address) || a.aliases.iter().any(|x| same(x)))
        }) {
            return Some(Recipient::Mailbox(a.clone()));
        }
        if let Some(g) = self.groups().find(|g| {
            g.address.as_deref().is_some_and(same)
                || self.group_aliases(g.id).iter().any(|x| same(x))
        }) {
            return Some(Recipient::Group(g.clone()));
        }
        self.resolve_x500(dn)
    }

    /// The `x500:` proxy addresses (without the prefix) of a mailbox account.
    pub fn account_x500(&self, id: i64) -> Vec<String> {
        self.accounts
            .get(&id)
            .map(|a| crate::snapshot::x500_of(&a.attrs))
            .unwrap_or_default()
    }

    /// The `x500:` proxy addresses (without the prefix) of a group.
    pub fn group_x500(&self, id: i64) -> Vec<String> {
        self.groups
            .get(&id)
            .map(|g| crate::snapshot::x500_of(&g.attrs))
            .unwrap_or_default()
    }

    /// Resolves addresses to deliveries: groups expanded, duplicates removed, unknown addresses listed as external.
    pub fn route<S: AsRef<str>>(&self, addresses: &[S]) -> Delivery {
        let mut accounts = BTreeSet::new();
        let mut folders = BTreeSet::new();
        let mut groups = BTreeSet::new();
        let mut external: Vec<String> = Vec::new();
        let add_external = |a: &str, external: &mut Vec<String>| {
            if !external.iter().any(|e| e.eq_ignore_ascii_case(a)) {
                external.push(a.to_owned());
            }
        };
        for addr in addresses {
            let addr = normalize_address(addr.as_ref());
            match self.index.get(&key(addr)) {
                Some(Target::Account(id)) => {
                    accounts.insert(*id);
                }
                Some(Target::PublicFolder(f)) => {
                    folders.insert(*f);
                }
                Some(Target::Contact(c)) => {
                    if let Some(c) = self.contacts.get(c) {
                        add_external(&c.address, &mut external);
                    }
                }
                Some(Target::Group(g)) => {
                    let e = self.expand_group(*g);
                    accounts.extend(e.accounts.iter().copied());
                    groups.extend(e.groups.iter().copied());
                    for c in &e.contacts {
                        if let Some(c) = self.contacts.get(c) {
                            add_external(&c.address, &mut external);
                        }
                    }
                }
                None => add_external(addr, &mut external),
            }
        }
        Delivery {
            accounts: accounts.into_iter().collect(),
            folders: folders.into_iter().collect(),
            external,
            groups: groups.into_iter().collect(),
        }
    }

    /// The mailbox an address belongs to (primary or alias), if any.
    pub fn account_for_address(&self, address: &str) -> Option<i64> {
        match self.index.get(&key(normalize_address(address))) {
            Some(Target::Account(id)) => Some(*id),
            _ => None,
        }
    }

    /// Direct and group grants both count.
    pub fn send_permission(&self, user: i64, from_address: &str) -> SendPermission {
        if let Some(Target::Group(g)) = self.index.get(&key(normalize_address(from_address))) {
            return self.group_send_permission(user, *g);
        }
        let Some(mailbox) = self.account_for_address(from_address) else {
            return SendPermission::Denied;
        };
        if mailbox == user {
            return SendPermission::Own;
        }
        let a = self.mailbox_access(user, mailbox);
        if a.send_as {
            SendPermission::SendAs
        } else if a.send_on_behalf {
            SendPermission::SendOnBehalf
        } else {
            SendPermission::Denied
        }
    }

    /// How `user` may use a group's address as the From of a message: Send As or Send on behalf granted on the group
    /// (directly or through a group the user is in). A deny is not possible on groups.
    pub fn group_send_permission(&self, user: i64, group_id: i64) -> SendPermission {
        let Some(g) = self.groups.get(&group_id) else {
            return SendPermission::Denied;
        };
        let mut bits = 0;
        for x in &g.grants {
            if self.covers(x.trustee, user) {
                bits |= x.rights;
            }
        }
        if bits & ex_store::mailbox_rights::SEND_AS != 0 {
            SendPermission::SendAs
        } else if bits & ex_store::mailbox_rights::SEND_ON_BEHALF != 0 {
            SendPermission::SendOnBehalf
        } else {
            SendPermission::Denied
        }
    }

    /// The delivery restriction check of one group for one sender, in Exchange's order: the exemptions, authentication,
    /// the rejected individuals, the accepted individuals, the rejected groups, the accepted groups, and finally the
    /// default (accepted when no accept list exists). An unresolved sender is on no list.
    pub fn check_group_delivery(
        &self,
        group_id: i64,
        sender: SenderContext,
    ) -> Result<(), Refusal> {
        let Some(g) = self.groups.get(&group_id) else {
            return Ok(());
        };
        let listed = |l: &[Trustee]| l.iter().filter_map(|t| target_of_trustee(*t)).collect::<Vec<_>>();
        self.restriction(g.group.internal_only, &listed(&g.senders), &listed(&g.rejects), sender)
    }

    /// The same check for a mailbox (`RestrictedItem.CheckDeliveryRestrictions` runs `ADRecipientRestriction.Check`
    /// for every recipient).
    pub fn check_mailbox_delivery(&self, id: i64, sender: SenderContext) -> Result<(), Refusal> {
        let Some(a) = self.accounts.get(&id) else {
            return Ok(());
        };
        self.restriction(
            a.attr(attrs::REQUIRE_SENDER_AUTH) == Some("true"),
            &self.sender_list(id, attrs::ACCEPT_SENDERS),
            &self.sender_list(id, attrs::REJECT_SENDERS),
            sender,
        )
    }

    /// The recipient an address belongs to, by any of its addresses.
    pub fn recipient_of(&self, address: &str) -> Option<Target> {
        self.index.get(&key(normalize_address(address))).copied()
    }

    /// A mailbox's accept or reject list (`attrs::ACCEPT_SENDERS` / `REJECT_SENDERS`); removed recipients are gone from it, as
    /// AD drops links to them.
    pub fn sender_list(&self, id: i64, name: &str) -> Vec<Target> {
        self.accounts
            .get(&id)
            .and_then(|a| a.attr(name))
            .into_iter()
            .flat_map(str::split_whitespace)
            .filter_map(TargetRef::parse)
            .map(|r| r.0)
            .filter(|t| self.exists(*t))
            .collect()
    }

    fn restriction(
        &self,
        internal_only: bool,
        senders: &[Target],
        rejects: &[Target],
        sender: SenderContext,
    ) -> Result<(), Refusal> {
        let identity = match sender.check {
            RestrictionSender::Exempt => return Ok(()),
            RestrictionSender::Account => sender.account.map(Target::Account),
            RestrictionSender::Resolved(t) => t,
        };
        if internal_only && !sender.authenticated {
            return Err(Refusal::InternalOnly);
        }
        if rejects.is_empty() && senders.is_empty() {
            return Ok(());
        }
        let default = || if senders.is_empty() { Ok(()) } else { Err(Refusal::SenderNotAllowed) };
        let Some(who) = identity else {
            return default();
        };
        // `AcceptMessagesOnlyFrom` and `RejectMessagesFrom` hold individuals, the `...DLMembers` lists hold groups.
        let individuals = |list: &[Target]| list.iter().any(|t| !matches!(t, Target::Group(_)) && *t == who);
        let via_groups = |list: &[Target]| {
            list.iter().any(|t| {
                let Target::Group(g) = t else { return false };
                let e = self.expand_group(*g);
                match who {
                    Target::Account(a) => e.accounts.contains(&a),
                    Target::Contact(c) => e.contacts.contains(&c),
                    Target::Group(n) => n != *g && e.groups.contains(&n),
                    Target::PublicFolder(_) => false,
                }
            })
        };
        if individuals(rejects) {
            return Err(Refusal::SenderRejected);
        }
        if individuals(senders) {
            return Ok(());
        }
        if via_groups(rejects) {
            return Err(Refusal::SenderGroupRejected);
        }
        if via_groups(senders) {
            return Ok(());
        }
        default()
    }

    /// Resolves recipient addresses like the categorizer: unknown addresses are reported, a group is checked
    /// against its delivery restrictions and expanded (nested groups are checked too, each group once, so cycles
    /// end; a refusing group fails by itself while the rest still goes out), contacts become external addresses,
    /// mail-enabled public folders need the Create right for the sender, every mailbox gets one copy, and a
    /// mailbox with a `ForwardingAddress` is forwarded (see [`Snapshot::categorize_with`]).
    pub fn categorize<S: AsRef<str>>(&self, sender: SenderContext, addresses: &[S]) -> Categorized {
        self.categorize_with(sender, addresses, &MessageState::default())
    }

    /// [`Snapshot::categorize`] for a message that carries resolver state from an earlier pass (a copy the
    /// Redirection Agent resubmitted).
    ///
    /// A mailbox whose `ForwardingAddress` names a recipient is replaced by that recipient, or kept as well with
    /// `DeliverToMailboxAndForward`. Every step records itself in the history of the new recipient
    /// (`Forwarded` / `DeliveredAndForwarded` / `Expanded` for a group); a mailbox that finds its own address in
    /// that history is a loop: reported (5.4.6) when every record up to it is `Forwarded`, else dropped silently.
    /// A forwarding target without a usable address fails the mailbox (5.2.14) unless it keeps its own copy.
    pub fn categorize_with<S: AsRef<str>>(
        &self,
        sender: SenderContext,
        addresses: &[S],
        message: &MessageState,
    ) -> Categorized {
        struct Pending {
            target: Target,
            /// The address the recipient was reached under (the RCPT address, or the primary address).
            email: String,
            history: Vec<HistoryRecord>,
        }
        let mut accounts = BTreeSet::new();
        let mut folders = BTreeSet::new();
        let mut visited = BTreeSet::new();
        let mut contacts_seen = BTreeSet::new();
        let mut external: Vec<String> = Vec::new();
        let mut unresolved: Vec<String> = Vec::new();
        let mut failures: Vec<RecipientFailure> = Vec::new();
        let mut redirects: Vec<Redirect> = Vec::new();
        let mut histories: BTreeMap<i64, Vec<HistoryRecord>> = BTreeMap::new();
        let mut redirect_handled = BTreeSet::new();
        let mut emails: BTreeMap<i64, String> = BTreeMap::new();
        let mut moderated: Vec<crate::moderation::Moderated> = Vec::new();
        let mut expansions: Vec<(String, Vec<String>)> = Vec::new();
        fn push_unique(list: &mut Vec<String>, a: &str) {
            if !list.iter().any(|e| e.eq_ignore_ascii_case(a)) {
                list.push(a.to_owned());
            }
        }
        fn fail(failures: &mut Vec<RecipientFailure>, address: &str, reason: FailureReason) {
            if !failures.iter().any(|x| x.address.eq_ignore_ascii_case(address) && x.reason == reason) {
                failures.push(RecipientFailure { address: address.to_owned(), reason });
            }
        }
        let mut work: std::collections::VecDeque<Pending> = std::collections::VecDeque::new();
        for addr in addresses {
            let addr = normalize_address(addr.as_ref());
            match self.index.get(&key(addr)) {
                None => push_unique(&mut unresolved, addr),
                Some(t) => work.push_back(Pending { target: *t, email: addr.to_owned(), history: Vec::new() }),
            }
        }
        // Every step of the chain adds one record, and a mailbox stops at its own address in the history, so the
        // work is bounded by the directory; the cap only guards against a corrupt directory.
        let mut budget = 100_000usize;
        while let Some(p) = work.pop_front() {
            budget = budget.saturating_sub(1);
            if budget == 0 {
                break;
            }
            match p.target {
                Target::Account(id) => {
                    let Some(a) = self.accounts.get(&id) else { continue };
                    if let Err(r) = self.check_mailbox_delivery(id, sender) {
                        let reason = match r {
                            Refusal::InternalOnly => FailureReason::MailboxRequiresAuthentication,
                            Refusal::SenderNotAllowed => FailureReason::MailboxRestricted,
                            Refusal::SenderRejected => FailureReason::MailboxRejectedSender,
                            Refusal::SenderGroupRejected => FailureReason::GroupRejectedSenderGroup,
                        };
                        fail(&mut failures, &p.email, reason);
                        continue;
                    }
                    // A moderated recipient gets no copy.
                    if !message.approved.iter().any(|x| x.eq_ignore_ascii_case(&p.email))
                        && let Some(m) = self.moderation_check(Target::Account(id), &p.email, sender.account)
                    {
                        if !moderated.iter().any(|x| x.target == m.target) {
                            moderated.push(m);
                        }
                        continue;
                    }
                    // A reference to a removed recipient is no forwarding (the store drops it with the recipient,
                    // as AD drops the linked altRecipient).
                    let fwd = a.attr(FORWARDING_ADDRESS).and_then(TargetRef::parse).filter(|r| self.exists(r.0));
                    let (Some(fwd), false) = (fwd, message.redirect_handled) else {
                        if accounts.insert(id) {
                            emails.insert(id, p.email.clone());
                            if !p.history.is_empty() {
                                histories.insert(id, p.history.clone());
                            }
                        }
                        continue;
                    };
                    let deliver_too = a.deliver_to_mailbox_and_forward();
                    let found = history_contains(&p.history, &p.email)
                        .or_else(|| history_contains(&message.history, &p.email));
                    match found {
                        Some(true) => {
                            fail(&mut failures, &p.email, FailureReason::ForwardingLoop);
                            continue;
                        }
                        Some(false) => continue,
                        None => {}
                    }
                    let mut history = p.history.clone();
                    history.push(HistoryRecord {
                        kind: if deliver_too { HistoryType::DeliveredAndForwarded } else { HistoryType::Forwarded },
                        address: p.email.clone(),
                    });
                    let target_email = self.facts(fwd.0).and_then(|f| f.primary.or(f.external));
                    match target_email {
                        Some(email) => {
                            redirects.push(Redirect {
                                account: id,
                                original: p.email.clone(),
                                target: email.clone(),
                                deliver_and_forward: deliver_too,
                            });
                            work.push_back(Pending { target: fwd.0, email, history });
                        }
                        _ if !deliver_too => {
                            fail(&mut failures, &p.email, FailureReason::ForwardingTargetNotFound);
                            continue;
                        }
                        _ => {}
                    }
                    if deliver_too && accounts.insert(id) {
                        redirect_handled.insert(id);
                        emails.insert(id, p.email.clone());
                        if !p.history.is_empty() {
                            histories.insert(id, p.history.clone());
                        }
                    }
                }
                Target::PublicFolder(f) => {
                    if folders.contains(&f) {
                        continue;
                    }
                    if self.can_deliver_to_folder(sender.account, f) {
                        folders.insert(f);
                    } else {
                        fail(&mut failures, &p.email, FailureReason::PublicFolderDenied);
                    }
                }
                Target::Contact(c) => {
                    if !contacts_seen.insert(c) {
                        continue;
                    }
                    if let Some(c) = self.contacts.get(&c) {
                        push_unique(&mut external, &c.address);
                    }
                }
                Target::Group(gid) => {
                    if !visited.insert(gid) {
                        continue;
                    }
                    let Some(g) = self.groups.get(&gid) else {
                        continue;
                    };
                    if let Err(r) = self.check_group_delivery(gid, sender) {
                        let reason = match r {
                            Refusal::InternalOnly => FailureReason::GroupRequiresAuthentication,
                            Refusal::SenderNotAllowed => FailureReason::GroupRestricted,
                            Refusal::SenderRejected => FailureReason::GroupRejectedSender,
                            Refusal::SenderGroupRejected => FailureReason::GroupRejectedSenderGroup,
                        };
                        failures.push(RecipientFailure { address: p.email.clone(), reason });
                        continue;
                    }
                    // A moderated group is not expanded; the approved message comes back for it.
                    if !message.approved.iter().any(|x| x.eq_ignore_ascii_case(&p.email))
                        && let Some(m) = self.moderation_check(Target::Group(gid), &p.email, sender.account)
                    {
                        if !moderated.iter().any(|x| x.target == m.target) {
                            moderated.push(m);
                        }
                        continue;
                    }
                    let mut history = p.history.clone();
                    history.push(HistoryRecord { kind: HistoryType::Expanded, address: p.email.clone() });
                    let label = |t: Target| -> Option<String> {
                        match t {
                            Target::Account(a) => self.accounts.get(&a).map(|a| a.address.clone()),
                            Target::Group(n) => self
                                .groups
                                .get(&n)
                                .map(|n| n.group.address.clone().unwrap_or_else(|| n.group.name.clone())),
                            Target::Contact(c) => self.contacts.get(&c).map(|c| c.address.clone()),
                            Target::PublicFolder(_) => None,
                        }
                    };
                    let mut members: Vec<Target> = Vec::new();
                    for m in &g.members {
                        match *m {
                            Member::Account(a) if self.accounts.contains_key(&a) => members.push(Target::Account(a)),
                            Member::Contact(c) => members.push(Target::Contact(c)),
                            Member::Group(n) => members.push(Target::Group(n)),
                            Member::Account(_) => {}
                        }
                    }
                    let (dyn_accounts, dyn_contacts, dyn_groups) = self.dynamic_members(g);
                    members.extend(dyn_accounts.into_iter().map(Target::Account));
                    members.extend(dyn_contacts.into_iter().map(Target::Contact));
                    members.extend(dyn_groups.into_iter().filter(|n| *n != gid).map(Target::Group));
                    expansions.push((p.email.clone(), members.iter().filter_map(|t| label(*t)).collect()));
                    for t in members {
                        if let Some(email) = label(t) {
                            work.push_back(Pending { target: t, email, history: history.clone() });
                        }
                    }
                }
            }
        }
        Categorized {
            delivery: Delivery {
                accounts: accounts.into_iter().collect(),
                folders: folders.into_iter().collect(),
                external,
                groups: visited.into_iter().collect(),
            },
            unresolved,
            failures,
            redirects,
            histories,
            redirect_handled: redirect_handled.into_iter().collect(),
            emails,
            moderated,
            expansions,
        }
    }

    /// Does the recipient this reference names still exist?
    fn exists(&self, t: Target) -> bool {
        match t {
            Target::Account(id) => self.accounts.contains_key(&id),
            Target::Group(id) => self.groups.contains_key(&id),
            Target::Contact(id) => self.contacts.contains_key(&id),
            Target::PublicFolder(_) => self.facts(t).is_some(),
        }
    }

    /// May `sender` mail this group? Applies `internal_only` and the group's accept and reject lists.
    pub fn check_group_sender(&self, group_id: i64, sender: Sender) -> Result<(), Refusal> {
        match sender {
            Sender::Account(id) => self.check_group_delivery(group_id, SenderContext { account: Some(id), authenticated: true, ..Default::default() }),
            Sender::External => self.check_group_delivery(group_id, SenderContext::default()),
        }
    }

    /// Room lists (groups flagged as such), visible ones first by name.
    pub fn room_lists(&self) -> Vec<&Group> {
        self.groups().filter(|g| g.room_list && !g.hidden).collect()
    }

    /// The room mailboxes of a room list (expanded; equipment and other kinds are left out).
    pub fn rooms_of(&self, room_list: i64) -> Vec<&AccountInfo> {
        let mut v: Vec<&AccountInfo> = self
            .expand_group(room_list)
            .accounts
            .iter()
            .filter_map(|id| self.accounts.get(id))
            .filter(|a| a.kind == AccountKind::Room)
            .collect();
        v.sort_by_key(|a| a.display_name.to_lowercase());
        v
    }

    /// The global address list: everything not hidden, sorted by display name.
    pub fn gal(&self) -> Vec<GalEntry> {
        let mut v = Vec::new();
        for a in self
            .accounts
            .values()
            .filter(|a| !a.hidden && a.kind != AccountKind::Public)
        {
            v.push(GalEntry {
                kind: GalKind::Mailbox(a.kind),
                display_name: a.display_name.clone(),
                address: a.address.clone(),
            });
        }
        for g in self.groups.values().map(|g| &g.group).filter(|g| !g.hidden) {
            if let Some(addr) = &g.address {
                v.push(GalEntry {
                    kind: GalKind::Group {
                        room_list: g.room_list,
                        dynamic: g.is_dynamic(),
                    },
                    display_name: g.display_name.clone(),
                    address: addr.clone(),
                });
            }
        }
        for c in self.contacts.values().filter(|c| !c.hidden) {
            v.push(GalEntry {
                kind: GalKind::Contact,
                display_name: c.display_name.clone(),
                address: c.address.clone(),
            });
        }
        for addrs in self.folder_addresses.values() {
            if let Some(addr) = addrs.first() {
                v.push(GalEntry {
                    kind: GalKind::PublicFolder,
                    display_name: addr.split('@').next().unwrap_or(addr).to_owned(),
                    address: addr.clone(),
                });
            }
        }
        v.sort_by(|a, b| {
            a.display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
                .then_with(|| a.address.cmp(&b.address))
        });
        v
    }

    /// Display name and trustee kind of a trustee, for messages.
    pub fn trustee_name(&self, t: Trustee) -> String {
        match t {
            Trustee::Account(id) => self
                .accounts
                .get(&id)
                .map_or_else(|| format!("account#{id}"), |a| a.address.clone()),
            Trustee::Group(id) => self.groups.get(&id).map_or_else(
                || format!("group#{id}"),
                |g| format!("group:{}", g.group.name),
            ),
            Trustee::Contact(id) => self
                .contacts
                .get(&id)
                .map_or_else(|| format!("contact#{id}"), |c| c.address.clone()),
            Trustee::Default => "default".into(),
            Trustee::Anonymous => "anonymous".into(),
        }
    }
}

fn target_of_trustee(t: Trustee) -> Option<Target> {
    match t {
        Trustee::Account(id) => Some(Target::Account(id)),
        Trustee::Group(id) => Some(Target::Group(id)),
        Trustee::Contact(id) => Some(Target::Contact(id)),
        Trustee::Default | Trustee::Anonymous => None,
    }
}
