//! Effective permissions: who may open, send as and see what, through direct and group grants.

use crate::snapshot::Snapshot;
use ex_store::{
    AccountKind, BookingList, BookingPolicy, FolderRole, Trustee, folder_rights, mailbox_rights,
};

/// One grant that contributed to a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contribution {
    pub trustee: Trustee,
    pub rights: u32,
}

/// What a user may do with a mailbox.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailboxAccess {
    /// The user's own mailbox.
    pub owner: bool,
    pub full_access: bool,
    pub send_as: bool,
    pub send_on_behalf: bool,
    /// Outlook should open the mailbox automatically (a FullAccess grant with automapping on).
    pub automap: bool,
    /// Grants that apply (direct, or through a group the user is in).
    pub via: Vec<Contribution>,
}

impl MailboxAccess {
    pub fn any(&self) -> bool {
        self.owner || self.full_access || self.send_as || self.send_on_behalf
    }
}

/// Effective rights on a folder, with the entries that produced them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderAccess {
    pub rights: u32,
    pub reason: FolderReason,
    pub via: Vec<Contribution>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FolderReason {
    /// Nothing matched and there is no default.
    #[default]
    None,
    /// The mailbox owner.
    Owner,
    /// FullAccess to the mailbox.
    FullAccess,
    /// A direct or group entry.
    Entry,
    /// The `Default` entry (no entry for the user or any of their groups).
    Default,
    /// The built-in Calendar fallback (free/busy), no `Default` entry stored.
    CalendarFallback,
    /// The `Anonymous` entry.
    Anonymous,
}

impl FolderAccess {
    pub fn has(&self, bits: u32) -> bool {
        self.rights & bits == bits
    }
}

/// A user's standing with a resource: what the booking engine needs from the directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BookingStanding {
    /// In the book-in policy: a request within policy is accepted automatically.
    pub may_book: bool,
    /// In the request-in policy: a request goes to the delegates for approval.
    pub may_request: bool,
    /// May ask for approval even when the request violates the policy.
    pub may_request_out_of_policy: bool,
}

impl Snapshot {
    // ------------------------------------------------------------------ mailbox level

    /// Mailbox-level access of `user` to `mailbox`.
    pub fn mailbox_access(&self, user: i64, mailbox: i64) -> MailboxAccess {
        let mut a = MailboxAccess::default();
        let Some(target) = self.accounts.get(&mailbox) else {
            return a;
        };
        if !self.accounts.contains_key(&user) {
            return a;
        }
        if user == mailbox {
            return MailboxAccess {
                owner: true,
                full_access: true,
                send_as: true,
                send_on_behalf: true,
                automap: false,
                via: vec![],
            };
        }
        if target.kind == AccountKind::Public {
            return a;
        }
        let mut bits = 0;
        let mut denied = 0;
        for g in self.grants.get(&mailbox).into_iter().flatten() {
            if self.covers(g.trustee, user) {
                bits |= g.rights;
                denied |= g.deny;
                if g.rights & mailbox_rights::FULL_ACCESS != 0
                    && g.automap
                    && g.trustee == Trustee::Account(user)
                {
                    a.automap = true;
                }
                if g.rights != 0 {
                    a.via.push(Contribution {
                        trustee: g.trustee,
                        rights: g.rights,
                    });
                }
            }
        }
        // An explicit deny ACE wins over every allow ACE, also one reached through a group.
        bits &= !denied;
        if bits & mailbox_rights::FULL_ACCESS == 0 {
            a.automap = false;
        }
        a.full_access = bits & mailbox_rights::FULL_ACCESS != 0;
        a.send_as = bits & mailbox_rights::SEND_AS != 0;
        a.send_on_behalf = bits & mailbox_rights::SEND_ON_BEHALF != 0;
        a
    }

    /// May `user` send mail with `mailbox` as the From address? (SendAs only; FullAccess does not imply it.)
    pub fn can_send_as(&self, user: i64, mailbox: i64) -> bool {
        self.mailbox_access(user, mailbox).send_as
    }

    /// May `user` send on behalf of `mailbox`? (SendAs also allows sending on behalf.)
    pub fn can_send_on_behalf(&self, user: i64, mailbox: i64) -> bool {
        let a = self.mailbox_access(user, mailbox);
        a.send_on_behalf || a.send_as
    }

    /// May `user` open `mailbox` as a delegate (or own it)?
    pub fn can_open(&self, user: i64, mailbox: i64) -> bool {
        let a = self.mailbox_access(user, mailbox);
        a.owner || a.full_access
    }

    /// Mailboxes `user` can reach other than their own, with the access they have, sorted by id.
    pub fn accessible_mailboxes(&self, user: i64) -> Vec<(i64, MailboxAccess)> {
        let mut v: Vec<(i64, MailboxAccess)> = self
            .grants
            .keys()
            .copied()
            .filter(|m| *m != user)
            .map(|m| (m, self.mailbox_access(user, m)))
            .filter(|(_, a)| a.any())
            .collect();
        v.sort_by_key(|(m, _)| *m);
        v
    }

    /// Mailboxes Outlook should open automatically for `user`.
    pub fn automapped_mailboxes(&self, user: i64) -> Vec<i64> {
        self.accessible_mailboxes(user)
            .into_iter()
            .filter(|(_, a)| a.full_access && a.automap)
            .map(|(m, _)| m)
            .collect()
    }

    // ------------------------------------------------------------------ folder level

    /// Effective rights of `user` (`None`: unauthenticated) on `folder` of `mailbox`.
    /// `role` is the folder's well-known role, used for the Calendar free/busy fallback.
    pub fn folder_access(
        &self,
        user: Option<i64>,
        mailbox: i64,
        folder: i64,
        role: Option<FolderRole>,
    ) -> FolderAccess {
        let acl = self.acls.get(&folder).map(Vec::as_slice).unwrap_or(&[]);
        let Some(user) = user else {
            return match acl.iter().find(|a| a.trustee == Trustee::Anonymous) {
                Some(a) => FolderAccess {
                    rights: a.rights,
                    reason: FolderReason::Anonymous,
                    via: vec![Contribution {
                        trustee: a.trustee,
                        rights: a.rights,
                    }],
                },
                None => FolderAccess::default(),
            };
        };
        if !self.accounts.contains_key(&user) {
            return FolderAccess::default();
        }
        let m = self.mailbox_access(user, mailbox);
        if m.owner {
            return FolderAccess {
                rights: folder_rights::ALL,
                reason: FolderReason::Owner,
                via: vec![],
            };
        }
        if m.full_access {
            return FolderAccess {
                rights: folder_rights::ALL,
                reason: FolderReason::FullAccess,
                via: m.via,
            };
        }
        let mut rights = 0;
        let mut via = Vec::new();
        for a in acl {
            if self.covers(a.trustee, user) {
                rights |= a.rights;
                via.push(Contribution {
                    trustee: a.trustee,
                    rights: a.rights,
                });
            }
        }
        if !via.is_empty() {
            return FolderAccess {
                rights,
                reason: FolderReason::Entry,
                via,
            };
        }
        if let Some(d) = acl.iter().find(|a| a.trustee == Trustee::Default) {
            return FolderAccess {
                rights: d.rights,
                reason: FolderReason::Default,
                via: vec![Contribution {
                    trustee: d.trustee,
                    rights: d.rights,
                }],
            };
        }
        if role == Some(FolderRole::Calendar) && self.public_account != Some(mailbox) {
            return FolderAccess {
                rights: folder_rights::FREE_BUSY_SIMPLE,
                reason: FolderReason::CalendarFallback,
                via: vec![],
            };
        }
        FolderAccess::default()
    }

    /// May a message from `sender` (`None`: outside the organisation) be delivered into a public folder?
    /// Needs the Create right, which the `Anonymous` entry grants to outsiders.
    pub fn can_deliver_to_folder(&self, sender: Option<i64>, folder: i64) -> bool {
        let Some(public) = self.public_account else {
            return false;
        };
        self.folder_access(sender, public, folder, None)
            .has(folder_rights::CREATE)
    }

    // ------------------------------------------------------------------ booking

    /// The booking policy of a resource: the stored one, or the default for a room or equipment mailbox
    /// that has none. `None` for other mailboxes without a stored policy.
    pub fn booking_policy(&self, resource: i64) -> Option<BookingPolicy> {
        match self.booking.get(&resource) {
            Some(p) => Some(p.clone()),
            None => self
                .accounts
                .get(&resource)
                .filter(|a| a.kind.is_resource())
                .map(|_| BookingPolicy::for_resource()),
        }
    }

    /// Trustees of one of the policy lists.
    pub fn booking_list(&self, resource: i64, list: BookingList) -> &[Trustee] {
        self.booking_acls
            .get(&(resource, list))
            .map_or(&[], Vec::as_slice)
    }

    /// Accounts that approve bookings of the resource (delegates, groups expanded).
    pub fn booking_delegates(&self, resource: i64) -> Vec<i64> {
        self.trustee_accounts(self.booking_list(resource, BookingList::Delegate))
            .into_iter()
            .collect()
    }

    /// What `requester` (`None`: outside the organisation) may do with the resource.
    pub fn booking_standing(&self, requester: Option<i64>, resource: i64) -> BookingStanding {
        let Some(policy) = self.booking_policy(resource) else {
            return BookingStanding::default();
        };
        let listed = |list| {
            requester.is_some_and(|u| {
                self.booking_list(resource, list)
                    .iter()
                    .any(|t| self.covers(*t, u))
            })
        };
        let internal = requester.is_some();
        BookingStanding {
            may_book: internal && (policy.all_book_in_policy || listed(BookingList::Book)),
            may_request: internal && (policy.all_request_in_policy || listed(BookingList::Request)),
            may_request_out_of_policy: policy.all_request_out_of_policy
                || listed(BookingList::OutOfPolicy),
        }
    }
}
