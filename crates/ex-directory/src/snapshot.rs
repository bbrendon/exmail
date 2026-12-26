//! An immutable, indexed copy of the directory. Built from [`DirectoryDump`]; every query is in memory.

use crate::opath::{self, Expr, Subject, Val};
use crate::props::RecipientSchema;
use crate::recipient_type;
use ex_store::{
    AccountKind, BookingList, BookingPolicy, Contact, DirectoryDump, FolderAce, Group, GroupGrant,
    MailboxGrant, Member, Source, Trustee, attrs,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

/// A mailbox in the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountInfo {
    pub id: i64,
    pub address: String,
    pub display_name: String,
    pub kind: AccountKind,
    pub hidden: bool,
    pub source: Source,
    /// The AD object of the mailbox (`distinguishedName`), when it comes from AD.
    pub ad_dn: Option<String>,
    /// The AD `objectGUID` of the mailbox (16 bytes as hex), when it comes from AD.
    pub ad_guid: Option<String>,
    pub aliases: Vec<String>,
    pub attrs: BTreeMap<String, String>,
    /// The mailbox has no password (shared, room, equipment).
    pub passwordless: bool,
}

impl AccountInfo {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.get(name).map(String::as_str)
    }

    /// `ForwardingSmtpAddress` (without the `smtp:` prefix).
    pub fn forwarding_smtp_address(&self) -> Option<&str> {
        self.attr(crate::shell::selfservice::FORWARDING_SMTP_ADDRESS)
            .map(crate::normalize_address)
            .filter(|a| !a.is_empty())
    }

    /// The mailbox owner allows out-of-office replies to external recipients (`ExternalOofOptions` is `External`, the
    /// default).
    pub fn allow_external_oofs(&self) -> bool {
        !self.attr(crate::shell::selfservice::EXTERNAL_OOF_OPTIONS).is_some_and(|v| v.eq_ignore_ascii_case("InternalOnly"))
    }

    /// `DeliverToMailboxAndForward`.
    pub fn deliver_to_mailbox_and_forward(&self) -> bool {
        self.attr(crate::shell::selfservice::DELIVER_TO_MAILBOX_AND_FORWARD) == Some("true")
    }

    /// `Name`: the directory object's name.
    pub fn name(&self) -> &str {
        self.attr(attrs::NAME).unwrap_or(&self.display_name)
    }

    /// `Alias` (`mailNickname`).
    pub fn alias(&self) -> String {
        self.attr(attrs::ALIAS)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                self.address
                    .split('@')
                    .next()
                    .unwrap_or(&self.address)
                    .to_owned()
            })
    }

    /// `RecipientTypeDetails`.
    pub fn recipient_type_details(&self) -> &'static str {
        recipient_type::account_details(self.kind)
    }
}

/// The accounts and contacts a group reaches, directly or through nested groups.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Expansion {
    pub accounts: BTreeSet<i64>,
    pub contacts: BTreeSet<i64>,
    /// Every group visited, the group itself included (nested ones too).
    pub groups: BTreeSet<i64>,
}

/// What an SMTP address is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    Account(i64),
    Group(i64),
    Contact(i64),
    PublicFolder(i64),
}

pub(crate) struct GroupData {
    pub(crate) group: Group,
    pub(crate) filter: Option<Result<Expr, String>>,
    pub(crate) members: Vec<Member>,
    /// `AcceptMessagesOnlyFrom` (accounts) and `AcceptMessagesOnlyFromDLMembers` (groups).
    pub(crate) senders: Vec<Trustee>,
    /// `RejectMessagesFrom` and `RejectMessagesFromDLMembers`.
    pub(crate) rejects: Vec<Trustee>,
    /// `ManagedBy`.
    pub(crate) owners: Vec<Trustee>,
    /// Send As / Send on behalf of the group address.
    pub(crate) grants: Vec<GroupGrant>,
    pub(crate) attrs: BTreeMap<String, String>,
    pub(crate) aliases: Vec<String>,
    expansion: OnceLock<Arc<Expansion>>,
}

pub struct Snapshot {
    pub(crate) generation: i64,
    pub(crate) accounts: HashMap<i64, AccountInfo>,
    pub(crate) groups: HashMap<i64, GroupData>,
    pub(crate) contacts: HashMap<i64, Contact>,
    pub(crate) contact_attrs: HashMap<i64, BTreeMap<String, String>>,
    pub(crate) index: HashMap<String, Target>,
    pub(crate) grants: HashMap<i64, Vec<MailboxGrant>>,
    pub(crate) acls: HashMap<i64, Vec<FolderAce>>,
    pub(crate) folder_addresses: HashMap<i64, Vec<String>>,
    pub(crate) booking: HashMap<i64, BookingPolicy>,
    pub(crate) booking_acls: HashMap<(i64, BookingList), Vec<Trustee>>,
    pub(crate) public_account: Option<i64>,
    pub(crate) pctx: crate::objprops::PropContext,
    /// Group ids by member (`memberOf`), built on first use.
    pub(crate) member_of: OnceLock<HashMap<Target, Vec<i64>>>,
    /// Reports by manager (`directReports`), built on first use.
    pub(crate) reports: OnceLock<HashMap<Target, Vec<Target>>>,
}

/// Is the DN `dn` the DN `base` or below it? RDNs compare case-insensitively, spaces around `,` and `=` are ignored.
pub(crate) fn dn_under(dn: &str, base: &str) -> bool {
    fn rdns(s: &str) -> Vec<String> {
        let (mut out, mut cur, mut esc) = (Vec::new(), String::new(), false);
        for c in s.chars() {
            if esc {
                cur.push(c);
                esc = false;
            } else if c == '\\' {
                cur.push(c);
                esc = true;
            } else if c == ',' {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.push(c);
            }
        }
        out.push(cur);
        out.into_iter()
            .map(|r| match r.split_once('=') {
                Some((k, v)) => format!("{}={}", k.trim().to_lowercase(), v.trim().to_lowercase()),
                None => r.trim().to_lowercase(),
            })
            .collect()
    }
    let (d, b) = (rdns(dn), rdns(base));
    d.len() >= b.len() && d[d.len() - b.len()..] == b[..]
}

pub(crate) fn key(address: &str) -> String {
    address.trim().to_lowercase()
}

/// The `x500:` proxy addresses (values without the prefix) an AD sync stored in the attributes of a recipient.
/// The contact attribute with the SMTP proxy addresses besides the external address, newline separated (the AD sync
/// writes it from `proxyAddresses`).
pub const CONTACT_SMTP_ALIASES: &str = "smtp_aliases";

/// The SMTP proxy addresses of a contact besides its external address.
fn contact_aliases(attrs: &BTreeMap<String, String>) -> Vec<String> {
    attrs
        .get(CONTACT_SMTP_ALIASES)
        .map(|v| v.split('\n').filter(|x| !x.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default()
}

pub fn x500_of(attrs: &BTreeMap<String, String>) -> Vec<String> {
    attrs
        .get(attrs::X500_ADDRESSES)
        .map(|v| {
            v.split('\n')
                .filter(|x| !x.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

impl Snapshot {
    pub(crate) fn build(d: DirectoryDump) -> Snapshot {
        let mut accounts: HashMap<i64, AccountInfo> = HashMap::new();
        let mut index: HashMap<String, Target> = HashMap::new();
        for (a, p) in d.accounts {
            index
                .entry(key(&a.primary_address))
                .or_insert(Target::Account(a.id));
            accounts.insert(
                a.id,
                AccountInfo {
                    id: a.id,
                    address: a.primary_address,
                    display_name: a.display_name,
                    kind: p.kind,
                    hidden: p.hidden,
                    source: p.source,
                    ad_dn: p.ad_dn.clone(),
                    ad_guid: p.ad_guid.clone(),
                    aliases: Vec::new(),
                    attrs: d
                        .attrs
                        .get(&p.id)
                        .map(|v| {
                            v.iter()
                                .map(|x| (x.name.clone(), x.value.clone()))
                                .collect()
                        })
                        .unwrap_or_default(),
                    passwordless: a.password_hash.is_none(),
                },
            );
        }
        // An `x500:` proxy address resolves its recipient like any other address (legacyExchangeDN of the old
        // organisation, kept by the AD sync).
        for a in accounts.values() {
            for x in x500_of(&a.attrs) {
                index
                    .entry(key(&format!("x500:{x}")))
                    .or_insert(Target::Account(a.id));
            }
        }
        for (addr, id) in d.addresses {
            if let Some(a) = accounts.get_mut(&id) {
                a.aliases.push(addr.clone());
                index.entry(key(&addr)).or_insert(Target::Account(id));
            }
        }
        let mut groups: HashMap<i64, GroupData> = HashMap::new();
        for g in d.groups {
            if let Some(a) = &g.address {
                index.entry(key(a)).or_insert(Target::Group(g.id));
            }
            let filter = g.filter.as_deref().map(|f| {
                match opath::parse(f, &RecipientSchema) {
                    Ok(Some(e)) => Ok(e),
                    Ok(None) => Err("empty filter".to_owned()),
                    Err(e) => {
                        tracing::warn!(group = %g.name, error = %e, "dynamic group filter does not parse; the group expands to nothing");
                        Err(e.to_string())
                    }
                }
            });
            let attrs = d
                .group_attrs
                .get(&g.id)
                .map(|v| {
                    v.iter()
                        .map(|x| (x.name.clone(), x.value.clone()))
                        .collect()
                })
                .unwrap_or_default();
            groups.insert(
                g.id,
                GroupData {
                    group: g,
                    filter,
                    members: Vec::new(),
                    senders: Vec::new(),
                    rejects: Vec::new(),
                    owners: Vec::new(),
                    grants: Vec::new(),
                    attrs,
                    aliases: Vec::new(),
                    expansion: OnceLock::new(),
                },
            );
        }
        for g in groups.values() {
            for x in x500_of(&g.attrs) {
                index
                    .entry(key(&format!("x500:{x}")))
                    .or_insert(Target::Group(g.group.id));
            }
        }
        for (addr, gid) in d.group_aliases {
            if let Some(g) = groups.get_mut(&gid) {
                g.aliases.push(addr.clone());
                index.entry(key(&addr)).or_insert(Target::Group(gid));
            }
        }
        for m in d.members {
            if let Some(g) = groups.get_mut(&m.group_id) {
                g.members.push(m.member);
            }
        }
        for (gid, t) in d.group_senders {
            if let Some(g) = groups.get_mut(&gid) {
                g.senders.push(t);
            }
        }
        for (gid, t) in d.group_rejects {
            if let Some(g) = groups.get_mut(&gid) {
                g.rejects.push(t);
            }
        }
        for (gid, t) in d.group_owners {
            if let Some(g) = groups.get_mut(&gid) {
                g.owners.push(t);
            }
        }
        for x in d.group_grants {
            if let Some(g) = groups.get_mut(&x.group_id) {
                g.grants.push(x);
            }
        }
        let mut contacts = HashMap::new();
        for c in d.contacts {
            index
                .entry(key(&c.address))
                .or_insert(Target::Contact(c.id));
            contacts.insert(c.id, c);
        }
        // The proxy addresses of a contact resolve it: `smtp:` ones and `x500:` ones (the legacyExchangeDN
        // kept by the AD sync). Accounts and groups were indexed first and win.
        for (id, list) in &d.contact_attrs {
            for a in list.iter().filter(|a| a.name == CONTACT_SMTP_ALIASES) {
                for x in a.value.split('\n').filter(|x| !x.is_empty()) {
                    index.entry(key(x)).or_insert(Target::Contact(*id));
                }
            }
            for a in list.iter().filter(|a| a.name == attrs::X500_ADDRESSES) {
                for x in a.value.split('\n').filter(|x| !x.is_empty()) {
                    index
                        .entry(key(&format!("x500:{x}")))
                        .or_insert(Target::Contact(*id));
                }
            }
        }
        let mut folder_addresses: HashMap<i64, Vec<String>> = HashMap::new();
        for (addr, folder) in d.folder_addresses {
            index
                .entry(key(&addr))
                .or_insert(Target::PublicFolder(folder));
            folder_addresses.entry(folder).or_default().push(addr);
        }
        let mut grants: HashMap<i64, Vec<MailboxGrant>> = HashMap::new();
        for g in d.mailbox_grants {
            grants.entry(g.account_id).or_default().push(g);
        }
        let mut acls: HashMap<i64, Vec<FolderAce>> = HashMap::new();
        for a in d.folder_acls {
            acls.entry(a.folder_id).or_default().push(a);
        }
        let mut booking_acls: HashMap<(i64, BookingList), Vec<Trustee>> = HashMap::new();
        for (acc, list, t) in d.booking_acls {
            booking_acls.entry((acc, list)).or_default().push(t);
        }
        Snapshot {
            generation: d.generation,
            accounts,
            groups,
            contacts,
            contact_attrs: d
                .contact_attrs
                .into_iter()
                .map(|(id, v)| (id, v.into_iter().map(|x| (x.name, x.value)).collect()))
                .collect(),
            index,
            grants,
            acls,
            folder_addresses,
            booking: d.booking,
            booking_acls,
            public_account: d.public_account,
            pctx: Default::default(),
            member_of: OnceLock::new(),
            reports: OnceLock::new(),
        }
    }

    /// The store's directory generation this snapshot was read at.
    pub fn generation(&self) -> i64 {
        self.generation
    }

    pub fn account(&self, id: i64) -> Option<&AccountInfo> {
        self.accounts.get(&id)
    }

    pub fn accounts(&self) -> impl Iterator<Item = &AccountInfo> {
        let mut v: Vec<&AccountInfo> = self.accounts.values().collect();
        v.sort_by_key(|a| a.id);
        v.into_iter()
    }

    pub fn group(&self, id: i64) -> Option<&Group> {
        self.groups.get(&id).map(|g| &g.group)
    }

    pub fn groups(&self) -> impl Iterator<Item = &Group> {
        let mut v: Vec<&Group> = self.groups.values().map(|g| &g.group).collect();
        v.sort_by_key(|g| g.name.to_lowercase());
        v.into_iter()
    }

    pub fn group_by_name(&self, name: &str) -> Option<&Group> {
        self.groups
            .values()
            .map(|g| &g.group)
            .find(|g| g.name.eq_ignore_ascii_case(name.trim()))
    }

    pub fn contact(&self, id: i64) -> Option<&Contact> {
        self.contacts.get(&id)
    }

    /// Why a dynamic group's filter is unusable, if it is.
    pub fn filter_error(&self, group_id: i64) -> Option<&str> {
        match self.groups.get(&group_id)?.filter.as_ref()? {
            Err(e) => Some(e),
            Ok(_) => None,
        }
    }

    /// Direct (stored) members of a group.
    pub fn direct_members(&self, group_id: i64) -> &[Member] {
        self.groups.get(&group_id).map_or(&[], |g| &g.members)
    }

    pub fn group_aliases(&self, group_id: i64) -> &[String] {
        self.groups.get(&group_id).map_or(&[], |g| &g.aliases)
    }

    /// Senders allowed to mail the group (empty: anyone).
    pub fn group_senders(&self, group_id: i64) -> &[Trustee] {
        self.groups.get(&group_id).map_or(&[], |g| &g.senders)
    }

    /// Senders refused by the group (`RejectMessagesFrom`, `RejectMessagesFromDLMembers`).
    pub fn group_rejects(&self, group_id: i64) -> &[Trustee] {
        self.groups.get(&group_id).map_or(&[], |g| &g.rejects)
    }

    /// `ManagedBy`.
    pub fn group_owners(&self, group_id: i64) -> &[Trustee] {
        self.groups.get(&group_id).map_or(&[], |g| &g.owners)
    }

    /// Rights granted on the group address (Send As, Send on behalf).
    pub fn group_grants(&self, group_id: i64) -> &[GroupGrant] {
        self.groups.get(&group_id).map_or(&[], |g| &g.grants)
    }

    pub fn group_attrs(&self, group_id: i64) -> Option<&BTreeMap<String, String>> {
        self.groups.get(&group_id).map(|g| &g.attrs)
    }

    pub fn contact_attrs(&self, contact_id: i64) -> Option<&BTreeMap<String, String>> {
        self.contact_attrs.get(&contact_id)
    }

    /// All accounts and contacts reachable from a group: static members, nested groups (any depth, cycles
    /// are fine) and dynamic filters. Computed once per snapshot and group.
    pub fn expand_group(&self, group_id: i64) -> Arc<Expansion> {
        let Some(root) = self.groups.get(&group_id) else {
            return Arc::new(Expansion::default());
        };
        root.expansion
            .get_or_init(|| Arc::new(self.compute_expansion(group_id)))
            .clone()
    }

    fn compute_expansion(&self, root: i64) -> Expansion {
        let mut out = Expansion::default();
        let mut stack = vec![root];
        while let Some(gid) = stack.pop() {
            if !out.groups.insert(gid) {
                continue; // already seen: this is what makes cycles harmless
            }
            let Some(g) = self.groups.get(&gid) else {
                continue;
            };
            for m in &g.members {
                match *m {
                    Member::Account(a) => {
                        if self.accounts.contains_key(&a) {
                            out.accounts.insert(a);
                        }
                    }
                    Member::Contact(c) => {
                        if self.contacts.contains_key(&c) {
                            out.contacts.insert(c);
                        }
                    }
                    Member::Group(n) => stack.push(n),
                }
            }
            let (accounts, contacts, groups) = self.dynamic_members(g);
            out.accounts.extend(accounts);
            out.contacts.extend(contacts);
            stack.extend(groups.into_iter().filter(|n| *n != gid));
        }
        out
    }

    /// Recipients a dynamic group's own filter selects, not through nested groups: mailboxes, contacts and other groups.
    // The LDAP query of the stored `RecipientFilter` (mailboxes, mail users, contacts and groups alike).
    pub(crate) fn dynamic_members(&self, g: &GroupData) -> (Vec<i64>, Vec<i64>, Vec<i64>) {
        let Some(Ok(filter)) = &g.filter else {
            return Default::default();
        };
        // Set by the AD sync; a recipient without an AD object is not in any container.
        let base = g
            .attrs
            .get(attrs::RECIPIENT_CONTAINER)
            .map(String::as_str)
            .filter(|b| !b.trim().is_empty());
        let within = |dn: Option<&str>| base.is_none_or(|b| dn.is_some_and(|d| dn_under(d, b)));
        let accounts = self
            .accounts
            .iter()
            .filter(|(id, a)| {
                within(a.ad_dn.as_deref())
                    && filter.matches(&RecipientView {
                        snap: self,
                        target: Target::Account(**id),
                    })
            })
            .map(|(id, _)| *id)
            .collect();
        let contacts = self
            .contacts
            .keys()
            .copied()
            .filter(|id| {
                base.is_none()
                    && filter.matches(&RecipientView {
                        snap: self,
                        target: Target::Contact(*id),
                    })
            })
            .collect();
        let groups = self
            .groups
            .iter()
            .filter(|(id, x)| {
                within(x.group.ad_dn.as_deref())
                    && filter.matches(&RecipientView {
                        snap: self,
                        target: Target::Group(**id),
                    })
            })
            .map(|(id, _)| *id)
            .collect();
        (accounts, contacts, groups)
    }

    /// Recipients (of any kind) a filter selects, for `Get-Recipient -Filter` and `-RecipientPreviewFilter`.
    pub fn filter_recipients(&self, filter: Option<&Expr>) -> Vec<Target> {
        let mut out: Vec<Target> = Vec::new();
        out.extend(self.accounts.keys().map(|i| Target::Account(*i)));
        out.extend(self.groups.keys().map(|i| Target::Group(*i)));
        out.extend(self.contacts.keys().map(|i| Target::Contact(*i)));
        out.extend(
            self.folder_addresses
                .keys()
                .map(|i| Target::PublicFolder(*i)),
        );
        out.retain(|t| {
            filter.is_none_or(|f| {
                f.matches(&RecipientView {
                    snap: self,
                    target: *t,
                })
            })
        });
        out
    }

    /// Is the account in the group (directly, nested or by filter)?
    pub fn is_member(&self, account_id: i64, group_id: i64) -> bool {
        self.expand_group(group_id).accounts.contains(&account_id)
    }

    /// Every group the account belongs to, through any path.
    pub fn groups_of(&self, account_id: i64) -> Vec<i64> {
        let mut v: Vec<i64> = self
            .groups
            .keys()
            .copied()
            .filter(|g| self.is_member(account_id, *g))
            .collect();
        v.sort_unstable();
        v
    }

    /// Does the trustee cover this account (the account itself, or a group it is in)?
    pub fn covers(&self, trustee: Trustee, account_id: i64) -> bool {
        match trustee {
            Trustee::Account(a) => a == account_id,
            Trustee::Group(g) => self.is_member(account_id, g),
            // an owner without a mailbox covers no account
            Trustee::Contact(_) | Trustee::Default | Trustee::Anonymous => false,
        }
    }

    /// Accounts a trustee list resolves to (groups expanded).
    pub fn trustee_accounts(&self, trustees: &[Trustee]) -> BTreeSet<i64> {
        let mut out = BTreeSet::new();
        for t in trustees {
            match *t {
                Trustee::Account(a) if self.accounts.contains_key(&a) => {
                    out.insert(a);
                }
                Trustee::Group(g) => out.extend(self.expand_group(g).accounts.iter().copied()),
                _ => {}
            }
        }
        out
    }

    pub fn public_account_id(&self) -> Option<i64> {
        self.public_account
    }
}

/// The facts about one recipient that `Get-Recipient`, filters and the property cmdlets read.
#[derive(Debug, Clone)]
pub struct Facts {
    pub name: String,
    pub display_name: String,
    pub alias: String,
    pub primary: Option<String>,
    /// Every SMTP address, primary first.
    pub addresses: Vec<String>,
    pub hidden: bool,
    pub details: &'static str,
    pub attrs: BTreeMap<String, String>,
    /// The external address of a contact or mail user.
    pub external: Option<String>,
}

impl Snapshot {
    /// The facts of a recipient.
    pub fn facts(&self, t: Target) -> Option<Facts> {
        match t {
            Target::Account(id) => {
                let a = self.accounts.get(&id)?;
                let mut addresses = vec![a.address.clone()];
                addresses.extend(a.aliases.iter().cloned());
                Some(Facts {
                    name: a.name().to_owned(),
                    display_name: a.display_name.clone(),
                    alias: a.alias(),
                    primary: Some(a.address.clone()),
                    addresses,
                    hidden: a.hidden,
                    details: a.recipient_type_details(),
                    attrs: a.attrs.clone(),
                    external: None,
                })
            }
            Target::Group(id) => {
                let g = self.groups.get(&id)?;
                let mut addresses: Vec<String> = g.group.address.iter().cloned().collect();
                addresses.extend(g.aliases.iter().cloned());
                let details = if g.group.is_dynamic() {
                    "DynamicDistributionGroup"
                } else if g.group.room_list {
                    "RoomList"
                } else if g.group.security {
                    "MailUniversalSecurityGroup"
                } else {
                    "MailUniversalDistributionGroup"
                };
                Some(Facts {
                    name: g.group.name.clone(),
                    display_name: g.group.display_name.clone(),
                    alias: g
                        .attrs
                        .get(attrs::ALIAS)
                        .cloned()
                        .unwrap_or_else(|| g.group.name.clone()),
                    primary: g.group.address.clone(),
                    addresses,
                    hidden: g.group.hidden,
                    details,
                    attrs: g.attrs.clone(),
                    external: None,
                })
            }
            Target::Contact(id) => {
                let c = self.contacts.get(&id)?;
                let attrs = self.contact_attrs.get(&id).cloned().unwrap_or_default();
                Some(Facts {
                    name: attrs
                        .get(attrs::NAME)
                        .cloned()
                        .unwrap_or_else(|| c.display_name.clone()),
                    display_name: c.display_name.clone(),
                    alias: attrs.get(attrs::ALIAS).cloned().unwrap_or_else(|| {
                        c.address.split('@').next().unwrap_or(&c.address).to_owned()
                    }),
                    // lab (`Get-Recipient` of a mail contact and a mail user): `PrimarySmtpAddress` is the external address
                    primary: Some(c.address.clone()),
                    // `EmailAddresses`: the external address first, then the other proxy addresses.
                    addresses: std::iter::once(c.address.clone()).chain(contact_aliases(&attrs)).collect(),
                    hidden: c.hidden,
                    details: if c.mail_user {
                        "MailUser"
                    } else {
                        "MailContact"
                    },
                    attrs,
                    external: Some(c.address.clone()),
                })
            }
            Target::PublicFolder(folder) => {
                let addrs = self.folder_addresses.get(&folder)?;
                let primary = addrs.first()?.clone();
                let local = primary.split('@').next().unwrap_or(&primary).to_owned();
                Some(Facts {
                    name: local.clone(),
                    display_name: local.clone(),
                    alias: local,
                    primary: Some(primary),
                    addresses: addrs.clone(),
                    hidden: false,
                    details: "PublicFolder",
                    attrs: BTreeMap::new(),
                    external: None,
                })
            }
        }
    }
}

/// A recipient seen by the filter evaluator.
pub(crate) struct RecipientView<'a> {
    pub(crate) snap: &'a Snapshot,
    pub(crate) target: Target,
}

impl Subject for RecipientView<'_> {
    // The LDAP attributes behind the properties (mailNickname, msExchRecipientTypeDetails, extensionAttributeN ...).
    fn values(&self, prop: &str) -> Vec<Val> {
        let Some(f) = self.snap.facts(self.target) else {
            return Vec::new();
        };
        let text = |s: &str| {
            if s.is_empty() {
                Vec::new()
            } else {
                vec![Val::text(s)]
            }
        };
        let attr = |name: &str| f.attrs.get(name).map(|v| text(v)).unwrap_or_default();
        match prop {
            "Name" => text(&f.name),
            "DisplayName" => text(&f.display_name),
            "Alias" => text(&f.alias),
            "PrimarySmtpAddress" | "WindowsEmailAddress" => {
                f.primary.as_deref().map(text).unwrap_or_default()
            }
            "EmailAddresses" => f
                .addresses
                .iter()
                .enumerate()
                .map(|(i, a)| Val::text(format!("{}:{a}", if i == 0 { "SMTP" } else { "smtp" })))
                .chain(
                    x500_of(&f.attrs)
                        .into_iter()
                        .map(|x| Val::text(format!("x500:{x}"))),
                )
                .collect(),
            "ExternalEmailAddress" => f
                .external
                .as_ref()
                .map(|a| vec![Val::text(format!("SMTP:{a}"))])
                .unwrap_or_default(),
            "HiddenFromAddressListsEnabled" => vec![Val::Bool(f.hidden)],
            "RequireSenderAuthenticationEnabled" => match self.target {
                Target::Group(id) => self
                    .snap
                    .groups
                    .get(&id)
                    .map(|g| vec![Val::Bool(g.group.internal_only)])
                    .unwrap_or_default(),
                Target::Account(_) => vec![Val::Bool(f.attrs.get(ex_store::attrs::REQUIRE_SENDER_AUTH).is_some_and(|v| v == "true"))],
                _ => Vec::new(),
            },
            "RecipientType" => vec![Val::text(recipient_type::recipient_type_of(f.details))],
            "RecipientTypeDetails" | "RecipientTypeDetailsValue" => vec![Val::text(f.details)],
            "ObjectClass" => match self.target {
                Target::Account(_) => ["top", "person", "organizationalPerson", "user"]
                    .map(Val::text)
                    .to_vec(),
                Target::Contact(_) if f.details == "MailUser" => {
                    ["top", "person", "organizationalPerson", "user"]
                        .map(Val::text)
                        .to_vec()
                }
                Target::Contact(_) => ["top", "person", "organizationalPerson", "contact"]
                    .map(Val::text)
                    .to_vec(),
                Target::Group(_) if f.details == "DynamicDistributionGroup" => {
                    vec![Val::text("top"), Val::text("msExchDynamicDistributionList")]
                }
                Target::Group(_) => vec![Val::text("top"), Val::text("group")],
                Target::PublicFolder(_) => vec![Val::text("top"), Val::text("publicFolder")],
            },
            "ObjectCategory" => match self.target {
                Target::Account(_) => vec![Val::text("person")],
                Target::Contact(_) if f.details == "MailUser" => vec![Val::text("person")],
                Target::Contact(_) => vec![Val::text("person")],
                Target::Group(_) if f.details == "DynamicDistributionGroup" => {
                    vec![Val::text("msExchDynamicDistributionList")]
                }
                Target::Group(_) => vec![Val::text("group")],
                Target::PublicFolder(_) => vec![Val::text("publicFolder")],
            },
            "UserPrincipalName" | "SamAccountName" => match self.target {
                Target::Account(_) => f
                    .primary
                    .as_deref()
                    .map(|p| {
                        text(if prop == "SamAccountName" {
                            p.split('@').next().unwrap_or(p)
                        } else {
                            p
                        })
                    })
                    .unwrap_or_default(),
                // A mail user's `userPrincipalName` (`New-MailUser -UserPrincipalName`).
                Target::Contact(_) if prop == "UserPrincipalName" => f.attrs.get("user_principal_name").map(|u| text(u)).unwrap_or_default(),
                _ => Vec::new(),
            },
            "Guid" => vec![Val::text(self.snap.object_guid(self.target).to_string())],
            "ExchangeGuid" => vec![Val::text(self.snap.exchange_guid(self.target).to_string())],
            "ArchiveGuid" => vec![Val::text(self.snap.archive_guid(self.target).to_string())],
            "EmailAddressPolicyEnabled" => vec![Val::Bool(Snapshot::email_address_policy_enabled(&f))],
            "UMEnabled" => vec![Val::Bool(false)],
            "IsInactiveMailbox" => match self.target {
                Target::Account(_) => vec![Val::Bool(false)],
                _ => Vec::new(),
            },
            "DistinguishedName" | "Id" => self
                .snap
                .distinguished_name(self.target)
                .map(|d| vec![Val::text(crate::objprops::normalize_dn(&d))])
                .unwrap_or_default(),
            "Database" => match self.snap.database(self.target) {
                Some(_) => vec![Val::text(crate::objprops::normalize_dn(&self.snap.database_dn()))],
                None => Vec::new(),
            },
            "Members" => match self.target {
                Target::Group(id) => self
                    .snap
                    .member_dns(id)
                    .iter()
                    .map(|d| Val::text(crate::objprops::normalize_dn(d)))
                    .collect(),
                _ => Vec::new(),
            },
            "ManagedBy" => match self.target {
                Target::Group(id) => self
                    .snap
                    .group_owners(id)
                    .iter()
                    .filter_map(|t| match t {
                        Trustee::Account(a) => self.snap.distinguished_name(Target::Account(*a)),
                        Trustee::Group(g) => self.snap.distinguished_name(Target::Group(*g)),
                        Trustee::Contact(c) => self.snap.distinguished_name(Target::Contact(*c)),
                        _ => None,
                    })
                    .map(|d| Val::text(crate::objprops::normalize_dn(&d)))
                    .collect(),
                _ => Vec::new(),
            },
            "MemberOfGroup" => self
                .snap
                .member_of_dns(self.target)
                .iter()
                .map(|d| Val::text(crate::objprops::normalize_dn(d)))
                .collect(),
            "DirectReports" => self
                .snap
                .direct_reports(self.target)
                .into_iter()
                .filter_map(|r| self.snap.distinguished_name(r))
                .map(|d| Val::text(crate::objprops::normalize_dn(&d)))
                .collect(),
            "ResourceMetaData" => match f.details {
                "RoomMailbox" => vec![Val::text("ResourceType:Room")],
                "EquipmentMailbox" => vec![Val::text("ResourceType:Equipment")],
                _ => Vec::new(),
            },
            "ResourceSearchProperties" => match f.details {
                "RoomMailbox" => vec![Val::text("Room")],
                "EquipmentMailbox" => vec![Val::text("Equipment")],
                _ => Vec::new(),
            },
            "ResourceCapacity" => f
                .attrs
                .get(attrs::CAPACITY)
                .and_then(|v| v.trim().parse::<i64>().ok())
                .map(|n| vec![Val::Int(n)])
                .unwrap_or_default(),
            other => match crate::props::attr_of(other) {
                Some(a) => attr(&a),
                None => Vec::new(),
            },
        }
    }
}

#[cfg(test)]
mod dn_tests {
    use super::dn_under;

    #[test]
    fn a_dn_is_under_its_container_by_whole_rdns() {
        assert!(dn_under(
            "CN=Bob,OU=People,DC=contoso,DC=com",
            "ou=people, dc=contoso,dc=com"
        ));
        assert!(dn_under(
            "OU=People,DC=contoso,DC=com",
            "OU=People,DC=contoso,DC=com"
        ));
        assert!(dn_under(
            "CN=Bob,OU=People,DC=contoso,DC=com",
            "DC=contoso,DC=com"
        ));
        assert!(!dn_under(
            "CN=Bob,OU=Remote,DC=contoso,DC=com",
            "OU=People,DC=contoso,DC=com"
        ));
        assert!(!dn_under(
            "CN=Bob,OU=XPeople,DC=contoso,DC=com",
            "OU=People,DC=contoso,DC=com"
        ));
        assert!(!dn_under("DC=com", "DC=contoso,DC=com"));
        assert!(dn_under("CN=Smith\\, Bob,OU=P,DC=c", "OU=P,DC=c"));
    }
}
