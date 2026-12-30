//! Active Directory directory synchronisation (`[ldap.sync]`): mail-enabled groups with their members, and user
//! attributes, are read from AD and written into the directory through `ex-store`.
//!
//! Exchange reads all of this straight from AD (ADGroup / ADUser), this server keeps its own copy, so the copy is
//! refreshed from the domain controller:
//!
//! * Groups: `objectClass=group` with a `mail` address (distribution or mail-enabled security group). Security groups
//!   without a mail address only with `sync_security_groups`.
//! * Members: the `member` attribute (DNs), retrieved with ranges (`member;range=0-1499`) for large groups, resolved
//!   through the DN of AD users / contacts / groups to the exmail recipient with the same address. Nested groups stay
//!   nested. Members without an exmail recipient are skipped and counted.
//! * Group lists: `managedBy` + `msExchCoManagedByLink` (ManagedBy), `authOrig` + `dLMemSubmitPerms` (accepted senders),
//!   `unauthOrig` + `dLMemRejectPerms` (rejected senders) become the owner / accept / reject lists of an AD group, which AD
//!   owns as a whole (the lists have no per-entry source). Delivery restrictions are enforced from those lists by
//!   `ex_directory` (`check_group_delivery`).
//! * Dynamic distribution groups (`msExchDynamicDistributionList`): the same properties as a group (addresses, lists,
//!   hidden, x500) plus the recipient filter (`msExchQueryFilter`, OPATH) and the container (`msExchDynamicDLBaseDN`); the
//!   members are what the filter selects, below the container, when mail is delivered. A filter that does not parse
//!   expands to nothing (logged).
//! * `primaryGroupID`: a user whose primary group is a synchronised group is a member of it (AD does not list it in `member`).
//! * `x500:` proxy addresses and the AD `legacyExchangeDN` (when it differs from the derived one) are kept in the `x500_addresses` attribute (legacyExchangeDN matching, `Get-Recipient`).
//! * `msExchRecipientTypeDetails`: shared, room and equipment mailboxes of AD become that kind of mailbox.
//! * Mail contacts (`objectClass=contact`) and mail users (users with `msExchRecipientTypeDetails` MailUser that have no
//!   exmail mailbox) become MailContact / MailUser recipients with source `ad`: the external address (`targetAddress`),
//!   display name, alias (`mailNickname`), hidden flag, x500 addresses and the usual attributes. Group members that are such
//!   objects resolve to them. A contact created locally is never changed.
//! * Users: attributes (the same LDAP attributes Exchange's recipient properties are stored in) go into
//!   `account_attr` with source `ad`; a value an administrator set locally is never overwritten.
//! * Mailbox forwarding: `altRecipient` (ForwardingAddress, a DN resolved to the exmail recipient after users, contacts
//!   and groups are written; unresolved: left as it is until a later run resolves it), `msExchGenericForwardingAddress`
//!   (ForwardingSmtpAddress) and `deliverAndRedirect` (DeliverToMailboxAndForward), stored as `Set-Mailbox` stores them.
//!   A dry run lists every mailbox AD gives forwarding.
//!
//! * A mailbox whose AD user is gone (no object with its `objectGUID` anywhere in its domain) is disconnected, its
//!   archive with it, and connected again when that user is back within the database's `MailboxRetention`; after it
//!   the mailbox is destroyed. A disabled, moved, renamed or filtered-out user is not gone (analysis/124).
//!
//! Everything is read first; nothing is written unless the whole read succeeded, so an unreachable or misbehaving
//! directory leaves the last synchronised state untouched. Only objects with source `ad` are changed or removed.

use crate::{AuthSetting, LdapAuth};
use ex_core::config::{AuthSource, CreateMailboxes, LdapSync};
use ex_directory::{
    Target, TargetRef,
    shell::{DELIVER_TO_MAILBOX_AND_FORWARD, FORWARDING_ADDRESS, FORWARDING_SMTP_ADDRESS},
};
use ex_store::{
    AccountKind, Disconnect, GroupList, GroupUpdate, Member, NewGroup, Source, Store, Trustee, attrs,
};
use ldap3::{Scope, SearchEntry, adapters::PagedResults};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt,
    panic::AssertUnwindSafe,
    time::Duration,
};
use tracing::{debug, info, warn};

/// Entries one search may return (users, groups, contacts each); more is refused, not truncated.
const MAX_ENTRIES: usize = 300_000;
/// Members of one group (over all ranges).
const MAX_MEMBERS: usize = 500_000;
/// Values of any other multi-valued attribute (`proxyAddresses`, `memberOf`).
const MAX_VALUES: usize = 5_000;
/// Longest attribute value taken from AD.
const MAX_VALUE_LEN: usize = 4096;
/// Longest a single search (all pages) may take.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(900);
/// Range retrievals per group.
const MAX_RANGES: usize = 10_000;
/// Attribute set on an AD-owned mailbox whose AD user has disappeared.
const AD_MISSING: &str = "ad_missing";

/// Why a synchronisation did not complete. Nothing was written for `Directory`; after `Store` the run may be partly
/// applied (every step is idempotent, the next run completes it).
#[derive(Debug)]
pub enum SyncError {
    /// The domain controller could not be reached or answered unusably.
    Directory(String),
    /// Writing to the store failed.
    Store(ex_store::Error),
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory(s) => write!(f, "directory: {s}"),
            Self::Store(e) => write!(f, "store: {e}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<ex_store::Error> for SyncError {
    fn from(e: ex_store::Error) -> Self {
        Self::Store(e)
    }
}

/// What a run did (or, with `dry_run`, would do).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncSummary {
    pub dry_run: bool,
    pub users_seen: usize,
    pub groups_seen: usize,
    /// Mail contacts and mail users read.
    pub contacts_seen: usize,
    pub contacts_added: usize,
    pub contacts_updated: usize,
    pub contacts_removed: usize,
    pub accounts_adopted: usize,
    pub accounts_created: usize,
    pub accounts_updated: usize,
    /// AD mailboxes disconnected because their user is gone.
    pub accounts_missing: usize,
    /// AD mailboxes whose user looks deleted but that were not disconnected, because too many did at once.
    pub missing_held: usize,
    /// Mailboxes whose user is not in its domain, where the rest of the forest could not be asked, and why.
    pub missing_undecided: Undecided,
    /// Disconnected mailboxes connected again because their user is back, and destroyed because it is not and
    /// `MailboxRetention` has passed.
    pub accounts_reconnected: usize,
    pub accounts_purged: usize,
    /// Dry run only: the addresses of the mailboxes that would be disconnected, and of those held back.
    pub missing: Vec<String>,
    pub missing_held_addresses: Vec<String>,
    pub attrs_set: usize,
    pub attrs_cleared: usize,
    /// Values an administrator pinned locally (not touched).
    pub attrs_pinned: usize,
    /// `thumbnailPhoto` read from AD: photos added, changed, removed, and left alone because an upload wrote them.
    pub photos_added: usize,
    pub photos_changed: usize,
    pub photos_removed: usize,
    pub photos_pinned: usize,
    pub groups_added: usize,
    pub groups_updated: usize,
    pub groups_removed: usize,
    pub members_added: usize,
    pub members_removed: usize,
    /// AD members without an exmail recipient (skipped).
    pub members_unresolved: usize,
    /// Owner, accept and reject lists of groups that changed.
    pub group_lists_updated: usize,
    /// Names or addresses already used by another exmail object (skipped).
    pub conflicts: usize,
    /// Mailboxes whose AD `altRecipient` names no exmail recipient yet: their ForwardingAddress stays as it is and the
    /// next run tries again.
    pub forwarding_unresolved: usize,
    /// Dry run only: every mailbox AD gives forwarding, for review before it takes effect.
    pub forwarding: Vec<ForwardingPlan>,
}

/// The forwarding AD gives a mailbox (`altRecipient`, `msExchGenericForwardingAddress`, `deliverAndRedirect`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardingPlan {
    /// The mailbox's primary address (its AD DN when it has none).
    pub mailbox: String,
    /// A mailbox this run creates.
    pub new_mailbox: bool,
    /// ForwardingAddress: the target's address (its DN when AD has no address for it).
    pub forwarding_address: Option<String>,
    /// The ForwardingAddress target is (or this run makes it) an exmail recipient.
    pub forwarding_address_resolves: bool,
    /// ForwardingSmtpAddress, without `smtp:`.
    pub forwarding_smtp_address: Option<String>,
    pub deliver_to_mailbox_and_forward: bool,
    /// Settings with a locally set value, which stays (`ForwardingAddress`, `ForwardingSmtpAddress`, ...).
    pub pinned: Vec<&'static str>,
}

impl fmt::Display for ForwardingPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:", self.mailbox)?;
        let mut sep = " ";
        if let Some(a) = &self.forwarding_address {
            write!(f, "{sep}ForwardingAddress {a}")?;
            if !self.forwarding_address_resolves {
                write!(f, " (no exmail recipient yet, not set)")?;
            }
            sep = ", ";
        }
        if let Some(a) = &self.forwarding_smtp_address {
            write!(f, "{sep}ForwardingSmtpAddress smtp:{a}")?;
            sep = ", ";
        }
        if self.deliver_to_mailbox_and_forward {
            write!(f, "{sep}DeliverToMailboxAndForward")?;
        }
        if self.new_mailbox {
            write!(f, " [new mailbox]")?;
        }
        if !self.pinned.is_empty() {
            write!(f, " [local value kept: {}]", self.pinned.join(", "))?;
        }
        Ok(())
    }
}

impl fmt::Display for SyncSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{}",
            if self.dry_run {
                "dry run (nothing written)"
            } else {
                "synchronised"
            }
        )?;
        writeln!(f, "users read:        {}", self.users_seen)?;
        writeln!(f, "groups read:       {}", self.groups_seen)?;
        writeln!(
            f,
            "contacts:          {} read, {} added, {} updated, {} removed",
            self.contacts_seen, self.contacts_added, self.contacts_updated, self.contacts_removed
        )?;
        writeln!(
            f,
            "mailboxes:         {} created, {} adopted, {} updated, {} disconnected (gone from AD){}, {} connected again, {} purged",
            self.accounts_created,
            self.accounts_adopted,
            self.accounts_updated,
            self.accounts_missing,
            match self.missing_held {
                0 => String::new(),
                n => format!(", {n} looking deleted but NOT disconnected (too many at once)"),
            },
            self.accounts_reconnected,
            self.accounts_purged
        )?;
        if let Some((n, why)) = &self.missing_undecided {
            writeln!(f, "not decided:       {n} mailboxes stay as they are: {why}")?;
        }
        writeln!(
            f,
            "attributes:        {} set, {} cleared, {} pinned locally",
            self.attrs_set, self.attrs_cleared, self.attrs_pinned
        )?;
        writeln!(
            f,
            "photos:            {} added, {} changed, {} removed, {} pinned locally",
            self.photos_added, self.photos_changed, self.photos_removed, self.photos_pinned
        )?;
        writeln!(
            f,
            "groups:            {} added, {} updated, {} removed",
            self.groups_added, self.groups_updated, self.groups_removed
        )?;
        writeln!(
            f,
            "members:           {} added, {} removed",
            self.members_added, self.members_removed
        )?;
        writeln!(f, "unresolved members: {}", self.members_unresolved)?;
        writeln!(f, "group lists:       {} updated", self.group_lists_updated)?;
        writeln!(f, "unresolved forwarding targets: {}", self.forwarding_unresolved)?;
        write!(f, "conflicts:         {}", self.conflicts)?;
        if self.dry_run {
            for a in &self.missing {
                write!(f, "\nwould disconnect:  {a}")?;
            }
            for a in &self.missing_held_addresses {
                write!(f, "\nlooks deleted, held back:  {a}")?;
            }
            write!(f, "\nmailboxes with forwarding in AD: {}", self.forwarding.len())?;
            for p in &self.forwarding {
                write!(f, "\n  {p}")?;
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------------------------------------ reading AD

/// One search result with lower-case attribute names.
#[derive(Debug, Default, Clone)]
pub(crate) struct Entry {
    pub dn: String,
    pub attrs: HashMap<String, Vec<String>>,
    pub bin: HashMap<String, Vec<Vec<u8>>>,
}

impl Entry {
    fn first(&self, name: &str) -> Option<&str> {
        self.attrs
            .get(name)
            .and_then(|v| v.first())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    }
    fn all(&self, name: &str) -> &[String] {
        self.attrs.get(name).map(Vec::as_slice).unwrap_or(&[])
    }
    /// `objectGUID` as lower-case hex (it is binary; a lucky one is valid UTF-8 and lands in the text attributes).
    fn guid(&self) -> Option<String> {
        let bytes: Vec<u8> = match self.bin.get("objectguid").and_then(|v| v.first()) {
            Some(b) => b.clone(),
            None => self.attrs.get("objectguid")?.first()?.as_bytes().to_vec(),
        };
        (bytes.len() == 16).then(|| bytes.iter().map(|b| format!("{b:02x}")).collect())
    }
}

/// A SID split into the domain part and the relative id (`objectSid`: revision, sub-authority count, 6 byte authority,
/// little endian sub-authorities).
fn parse_sid(b: &[u8]) -> Option<(Vec<u8>, u32)> {
    let n = *b.get(1)? as usize;
    if b.first() != Some(&1) || n == 0 || n > 15 || b.len() != 8 + 4 * n {
        return None;
    }
    let rid = u32::from_le_bytes(b[b.len() - 4..].try_into().ok()?);
    Some((b[..b.len() - 4].to_vec(), rid))
}

/// The string form of a binary SID (`S-1-5-21-a-b-c-rid`); the authority is a 48-bit big-endian number.
fn sid_string(b: &[u8]) -> Option<String> {
    parse_sid(b)?;
    let authority = b[2..8].iter().fold(0u64, |a, x| (a << 8) | u64::from(*x));
    let mut out = format!("S-1-{authority}");
    for c in b[8..].as_chunks::<4>().0 {
        out.push_str(&format!("-{}", u32::from_le_bytes(*c)));
    }
    Some(out)
}

impl Entry {
    /// `objectSid` as a string.
    fn sid_str(&self) -> Option<String> {
        match self.bin.get("objectsid").and_then(|v| v.first()) {
            Some(b) => sid_string(b),
            None => sid_string(self.attrs.get("objectsid")?.first()?.as_bytes()),
        }
    }

    fn sid(&self) -> Option<(Vec<u8>, u32)> {
        match self.bin.get("objectsid").and_then(|v| v.first()) {
            Some(b) => parse_sid(b),
            None => parse_sid(self.attrs.get("objectsid")?.first()?.as_bytes()),
        }
    }
}

fn parse_entry(re: ldap3::ResultEntry) -> Result<Entry, String> {
    // ldap3 panics on a malformed entry; a partial read must never be applied, so that fails the run.
    let se = std::panic::catch_unwind(AssertUnwindSafe(|| SearchEntry::construct(re)))
        .map_err(|_| "malformed search entry".to_owned())?;
    let mut e = Entry {
        dn: se.dn,
        ..Default::default()
    };
    for (k, v) in se.attrs {
        let key = k.to_ascii_lowercase();
        // `thumbnailPhoto` is binary; one that happens to be valid UTF-8 is not subject to the text limits.
        if key == "thumbnailphoto" {
            e.bin.entry(key).or_default().extend(v.into_iter().take(2).map(String::into_bytes));
            continue;
        }
        let cap = if key == "member" || key.starts_with("member;") {
            MAX_MEMBERS
        } else {
            MAX_VALUES
        };
        let mut vals: Vec<String> = v
            .into_iter()
            .filter(|s| s.len() <= MAX_VALUE_LEN)
            .take(cap)
            .collect();
        vals.shrink_to_fit();
        e.attrs.insert(key, vals);
    }
    for (k, v) in se.bin_attrs {
        e.bin
            .insert(k.to_ascii_lowercase(), v.into_iter().take(4).collect());
    }
    Ok(e)
}

/// Case and spacing independent form of a DN, for comparing `member` values with `distinguishedName`.
pub(crate) fn norm_dn(dn: &str) -> String {
    let mut out = String::with_capacity(dn.len());
    let mut prev_sep = true;
    let mut chars = dn.trim().chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(c);
            if let Some(n) = chars.next() {
                out.extend(n.to_lowercase());
            }
            prev_sep = false;
            continue;
        }
        if c == ' ' && (prev_sep || matches!(chars.peek(), Some(',' | '=' | ' '))) {
            continue;
        }
        prev_sep = matches!(c, ',' | '=');
        out.extend(c.to_lowercase());
    }
    out
}

/// A syntactically usable lower-case mail address.
fn clean_address(s: &str) -> Option<String> {
    let a = s.trim().to_ascii_lowercase();
    let ok = a.len() <= 320
        && a.split_once('@')
            .is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !d.contains('@'))
        && !a.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then_some(a)
}

/// Primary address and aliases from `mail` and `proxyAddresses` (`SMTP:` is the primary, `smtp:` aliases).
fn addresses(e: &Entry) -> (Option<String>, Vec<String>) {
    let mut primary: Option<String> = None;
    let mut all: Vec<String> = Vec::new();
    for p in e.all("proxyaddresses") {
        let Some((prefix, rest)) = p.split_once(':') else {
            continue;
        };
        if !prefix.eq_ignore_ascii_case("smtp") {
            continue;
        }
        let Some(a) = clean_address(rest) else {
            continue;
        };
        if prefix == "SMTP" && primary.is_none() {
            primary = Some(a.clone());
        }
        if !all.contains(&a) {
            all.push(a);
        }
    }
    let mail = e.first("mail").and_then(clean_address);
    let primary = primary.or(mail.clone()).or_else(|| all.first().cloned());
    if let Some(m) = mail
        && !all.contains(&m)
    {
        all.push(m);
    }
    let aliases = all
        .into_iter()
        .filter(|a| Some(a) != primary.as_ref())
        .collect();
    (primary, aliases)
}

/// The `x500:` proxy addresses (a legacyExchangeDN of the old organisation), as they are, without duplicates, then the
/// AD `legacyExchangeDN` of the object when it is not the DN exmail derives for `primary`.
fn x500_addresses(e: &Entry, primary: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut len = 0;
    let proxies = e
        .all("proxyaddresses")
        .iter()
        .filter_map(|p| {
            p.split_once(':')
                .filter(|(prefix, _)| prefix.eq_ignore_ascii_case("x500"))
                .map(|(_, r)| r)
        })
        .collect::<Vec<_>>();
    let derived = primary.map(ex_core::ids::legacy_dn);
    let legacy = e.first("legacyexchangedn").filter(|d| {
        derived
            .as_deref()
            .is_none_or(|x| !x.eq_ignore_ascii_case(d.trim()))
    });
    for rest in proxies.into_iter().chain(legacy) {
        let rest = rest.trim();
        if !rest.starts_with('/') || rest.chars().any(char::is_control) {
            continue;
        }
        if out.iter().any(|x| x.eq_ignore_ascii_case(rest)) {
            continue;
        }
        // One attribute value holds them all (a sane bound for untrusted input): the rest is dropped, never cut in the middle.
        if len + rest.len() + 1 > attrs::MAX_X500_VALUE {
            break;
        }
        len += rest.len() + 1;
        out.push(rest.to_owned());
    }
    out
}

/// What a mailbox kind `msExchRecipientTypeDetails` says it is; `None` for a value that is no mailbox type here.
fn kind_of_details(v: u64) -> Option<AccountKind> {
    match v {
        1 | 2 | 8 => Some(AccountKind::User),
        4 => Some(AccountKind::Shared),
        0x10 => Some(AccountKind::Room),
        0x20 => Some(AccountKind::Equipment),
        _ => None,
    }
}

/// The built-in map: exmail attribute -> LDAP attribute.
// The LDAP attributes behind the recipient properties (ADOrgPersonSchema, ADUserSchema, ADRecipientSchema).
fn default_attribute_map() -> BTreeMap<String, String> {
    let mut m: BTreeMap<String, String> = [
        (attrs::DEPARTMENT, "department"),
        (attrs::OFFICE, "physicalDeliveryOfficeName"),
        (attrs::COMPANY, "company"),
        (attrs::TITLE, "title"),
        (attrs::PHONE, "telephoneNumber"),
        (attrs::MOBILE, "mobile"),
        (attrs::MANAGER, "manager"),
        (attrs::CITY, "l"),
        (attrs::COUNTRY, "co"),
        (attrs::STATE, "st"),
        (attrs::POSTAL_CODE, "postalCode"),
        (attrs::STREET, "streetAddress"),
        (attrs::FAX, "facsimileTelephoneNumber"),
        (attrs::HOME_PHONE, "homePhone"),
        (attrs::NOTES, "info"),
        (attrs::FIRST_NAME, "givenName"),
        (attrs::LAST_NAME, "sn"),
        (attrs::INITIALS, "initials"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    for n in 1..=15u8 {
        m.insert(attrs::custom_attribute(n), format!("extensionAttribute{n}"));
    }
    for n in 1..=5u8 {
        m.insert(
            attrs::extension_custom_attribute(n),
            format!("msExchExtensionCustomAttribute{n}"),
        );
    }
    m
}

/// The effective map: built-in entries overridden or extended by `[ldap.sync] attribute_map`.
pub(crate) fn attribute_map(sync: &LdapSync) -> BTreeMap<String, String> {
    let mut m = default_attribute_map();
    for (k, v) in &sync.attribute_map {
        if v.is_empty() {
            m.remove(k);
        } else {
            m.insert(k.clone(), v.clone());
        }
    }
    m
}

pub(crate) const DEFAULT_USER_FILTER: &str = "(&(objectCategory=person)(objectClass=user))";
pub(crate) const DEFAULT_GROUP_FILTER: &str = "(&(objectClass=group)(mail=*))";
const ALL_GROUPS_FILTER: &str = "(objectClass=group)";
const DYNAMIC_GROUP_FILTER: &str = "(objectClass=msExchDynamicDistributionList)";
// A mail contact is an `objectClass=contact` with `targetAddress` (MailContact); `mail` / `proxyAddresses` alone
// also give an address.
const CONTACT_FILTER: &str =
    "(&(objectClass=contact)(|(targetAddress=*)(mail=*)(proxyAddresses=*)))";

/// Pages through a subtree search. Any failure, a result that is not "success" or too many entries is an error: a
/// partial result must not be mistaken for the whole directory.
async fn search_paged(
    ldap: &mut ldap3::Ldap,
    base: &str,
    filter: &str,
    attributes: Vec<String>,
    page: i32,
) -> Result<Vec<Entry>, String> {
    let run = async {
        let mut stream = ldap
            .streaming_search_with(
                PagedResults::<String, Vec<String>>::new(page),
                base,
                Scope::Subtree,
                filter,
                attributes,
            )
            .await
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        while let Some(re) = stream.next().await.map_err(|e| e.to_string())? {
            if re.is_ref() || re.is_intermediate() {
                continue;
            }
            if out.len() >= MAX_ENTRIES {
                return Err(format!("more than {MAX_ENTRIES} entries for {filter}"));
            }
            out.push(parse_entry(re)?);
        }
        let res = stream.finish().await;
        if res.rc != 0 {
            return Err(format!(
                "search failed (LDAP result {}: {})",
                res.rc, res.text
            ));
        }
        Ok(out)
    };
    tokio::time::timeout(SEARCH_TIMEOUT, run)
        .await
        .map_err(|_| "search timed out".to_owned())?
}

/// `member` (and `member;range=a-b`) values of a group entry; fetches the remaining ranges.
// AD returns at most MaxValRange (1500) values per attribute and names the slice `member;range=0-1499`.
async fn group_members(
    ldap: &mut ldap3::Ldap,
    e: &Entry,
    op_timeout: Duration,
) -> Result<Vec<String>, String> {
    fn take(e: &Entry, out: &mut Vec<String>) -> Result<Option<u64>, String> {
        let mut next = None;
        for (k, v) in &e.attrs {
            if k == "member" {
                out.extend(v.iter().cloned());
            } else if let Some(r) = k.strip_prefix("member;range=") {
                out.extend(v.iter().cloned());
                let (_, hi) = r.split_once('-').ok_or_else(|| format!("bad range {k}"))?;
                if hi != "*" {
                    next = Some(hi.parse::<u64>().map_err(|_| format!("bad range {k}"))? + 1);
                }
            }
        }
        if out.len() > MAX_MEMBERS {
            return Err(format!(
                "group {} has more than {MAX_MEMBERS} members",
                e.dn
            ));
        }
        Ok(next)
    }
    let mut out = Vec::new();
    let mut next = take(e, &mut out)?;
    let mut rounds = 0;
    while let Some(start) = next {
        rounds += 1;
        if rounds > MAX_RANGES {
            return Err(format!("too many member ranges for {}", e.dn));
        }
        let attr = format!("member;range={start}-*");
        let res = ldap
            .with_timeout(op_timeout)
            .search(&e.dn, Scope::Base, "(objectClass=*)", vec![attr])
            .await
            .map_err(|e| e.to_string())?;
        let (entries, result) = res.success().map_err(|e| e.to_string())?;
        let _ = result;
        let re = entries
            .into_iter()
            .next()
            .ok_or_else(|| format!("range retrieval of {} returned nothing", e.dn))?;
        let chunk = parse_entry(re)?;
        let before = out.len();
        // The server must continue where we asked; anything else would loop or skip members.
        let range_ok = chunk.attrs.keys().any(|k| {
            k.strip_prefix("member;range=").is_some_and(|r| {
                r.split_once('-')
                    .is_some_and(|(lo, _)| lo.parse::<u64>().ok() == Some(start))
            })
        });
        if !range_ok {
            return Err(format!(
                "range retrieval of {} did not return member;range={start}",
                e.dn
            ));
        }
        next = take(&chunk, &mut out)?;
        if out.len() == before && next.is_some() {
            return Err(format!("range retrieval of {} made no progress", e.dn));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------ records

#[derive(Debug, Clone)]
struct UserRec {
    dn: String,
    guid: Option<String>,
    primary: Option<String>,
    aliases: Vec<String>,
    display: Option<String>,
    hidden: bool,
    member_of: HashSet<String>,
    kind: Option<AccountKind>,
    sid: Option<(Vec<u8>, u32)>,
    primary_group: Option<u32>,
    /// exmail attribute -> value from AD (`None`: absent in AD). `manager` holds the manager's normalised DN.
    values: BTreeMap<String, Option<String>>,
    /// `msExchRecipientTypeDetails` is MailUser: a user with an external mailbox, no mailbox here.
    mail_user: bool,
    /// `userAccountControl` has ACCOUNTDISABLE; `None` when AD did not send a readable value (the stored flag stays).
    disabled: Option<bool>,
    /// `altRecipient` (ForwardingAddress), the normalised DN of the recipient mail is forwarded to.
    alt_recipient: Option<String>,
    /// `thumbnailPhoto`: `Some(None)` AD has none, `Some(Some(_))` an image, `None` unusable (too big, not an image, several
    /// values): the stored photo stays as it is.
    thumbnail: Option<Option<Vec<u8>>>,
}

/// `thumbnailPhoto` of an entry, bounded and checked to be a picture.
fn thumbnail_of(e: &Entry) -> Option<Option<Vec<u8>>> {
    let vals = e.bin.get("thumbnailphoto").map(Vec::as_slice).unwrap_or(&[]);
    match vals {
        [] => Some(None),
        [v] if v.is_empty() => Some(None),
        [v] if v.len() <= ex_store::photo::MAX_AD_THUMBNAIL && ex_store::photo::image_of(v.clone()).as_deref() == Some(v.as_slice()) => Some(Some(v.clone())),
        _ => None,
    }
}

/// A mail contact or mail user of AD.
#[derive(Debug, Clone)]
struct ContactRec {
    dn: String,
    guid: Option<String>,
    /// `targetAddress` (else the primary SMTP address), lower case.
    address: String,
    display: String,
    mail_user: bool,
    hidden: bool,
    /// exmail attribute -> value from AD, as for users; `manager` holds the manager's normalised DN.
    values: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone)]
struct GroupRec {
    dn: String,
    name: String,
    display: String,
    primary: Option<String>,
    aliases: Vec<String>,
    security: bool,
    hidden: bool,
    require_auth: bool,
    members: Vec<String>,
    x500: Vec<String>,
    sid: Option<(Vec<u8>, u32)>,
    /// Normalised DNs. `ManagedBy`, accepted and rejected senders.
    owners: Vec<String>,
    accept: Vec<String>,
    reject: Vec<String>,
    /// A dynamic distribution group (`msExchDynamicDistributionList`).
    dynamic: Option<DynamicRec>,
}

/// What AD stores of a dynamic distribution group's recipient filter.
#[derive(Debug, Clone)]
struct DynamicRec {
    /// `msExchQueryFilter`, the OPATH filter; empty when AD has none (the group then expands to nothing).
    filter: String,
    /// `msExchDynamicDLBaseDN` (`RecipientContainer`).
    container: Option<String>,
}

struct Fetched {
    users: Vec<UserRec>,
    contacts: Vec<ContactRec>,
    groups: Vec<GroupRec>,
    /// Normalised DN -> primary address, for users, mail users and contacts.
    dn_address: HashMap<String, String>,
    /// Account -> what AD says about its user, for AD mailboxes the searches above did not return. An account that
    /// is not in here could not be asked about.
    elsewhere: HashMap<i64, Elsewhere>,
}

/// An AD mailbox's user, looked up by `objectGUID` in its whole domain.
#[derive(Debug, Clone, Copy)]
enum Elsewhere {
    /// Still there: outside `base_dn`, or `user_filter` leaves it out.
    Present { disabled: Option<bool> },
    Gone,
}

/// `objectGUID` values per lookup search.
const GUID_BATCH: usize = 100;

/// The naming context a DN lies in: its `DC=` components.
fn domain_of(dn: &str) -> Option<&str> {
    let low = dn.to_ascii_lowercase();
    let at = if low.starts_with("dc=") { 0 } else { low.find(",dc=")? + 1 };
    dn.get(at..)
}

/// `(|(objectGUID=\..)...)` for GUIDs as [`Entry::guid`] writes them.
fn guid_filter<'a>(guids: impl Iterator<Item = &'a str>) -> String {
    let mut f = String::from("(|");
    for g in guids {
        f.push_str("(objectGUID=");
        for pair in g.as_bytes().chunks(2) {
            f.push('\\');
            f.extend(pair.iter().map(|b| *b as char));
        }
        f.push(')');
    }
    f.push(')');
    f
}

/// Mailboxes whose user the domain does not have but the forest might: how many, and why it cannot be told.
pub type Undecided = Option<(usize, String)>;

/// Asks AD about the AD mailboxes whose user the configured searches did not return, so that a changed `base_dn` or
/// `user_filter` is not taken for a deleted user. Only a search that succeeds says anything: a failed one leaves its
/// accounts out.
///
/// A user moved to another domain of the forest keeps its `objectGUID`: those not in their domain are looked for in
/// the global catalog. Without it "gone" holds only in a forest of one domain; else they are left out too.
async fn look_up_absent(
    auth: &LdapAuth,
    store: &Store,
    sync: &LdapSync,
    users: &[UserRec],
) -> Result<(HashMap<i64, Elsewhere>, Undecided), SyncError> {
    let found: HashSet<&str> = users.iter().filter_map(|u| u.guid.as_deref()).collect();
    let base = sync.base_dn.as_deref().or(auth.config().base_dn.as_deref());
    let mut wanted: BTreeMap<String, Vec<(i64, String)>> = BTreeMap::new();
    let connected = store
        .account_profiles()
        .await?
        .into_iter()
        .filter(|p| p.source == Source::Ad && p.kind != AccountKind::Public)
        .map(|p| (p.id, p.ad_guid, p.ad_dn));
    let disconnected = store.disconnected_mailboxes().await?.into_iter().filter(|m| m.missing).map(|m| (m.id, m.ad_guid, m.ad_dn));
    for (id, guid, dn) in connected.chain(disconnected) {
        let Some(guid) = guid.filter(|g| g.len() == 32 && g.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            continue;
        };
        if found.contains(guid.as_str()) {
            continue;
        }
        let Some(domain) = dn.as_deref().and_then(domain_of).or_else(|| base.and_then(domain_of))
        else {
            continue;
        };
        wanted.entry(domain.to_ascii_lowercase()).or_default().push((id, guid));
    }
    let mut out = HashMap::new();
    if wanted.is_empty() {
        return Ok((out, None));
    }
    let mut ldap = match auth.sync_connection().await {
        Ok(l) => l,
        Err(e) => {
            warn!(error = %e, "AD sync: cannot look up the users not returned; no mailbox is disconnected or purged");
            return Ok((out, None));
        }
    };
    for (domain, accounts) in &wanted {
        for chunk in accounts.chunks(GUID_BATCH) {
            let filter = guid_filter(chunk.iter().map(|(_, g)| g.as_str()));
            let attrs = ["objectGUID", "userAccountControl"].map(str::to_owned).to_vec();
            match search_paged(&mut ldap, domain, &filter, attrs, sync.page_size).await {
                Ok(entries) => {
                    let there: HashMap<String, Option<bool>> = entries
                        .iter()
                        .filter_map(|e| Some((e.guid()?, account_disabled(e.first("useraccountcontrol")))))
                        .collect();
                    for (id, guid) in chunk {
                        let state = match there.get(guid) {
                            Some(d) => Elsewhere::Present { disabled: *d },
                            None => Elsewhere::Gone,
                        };
                        out.insert(*id, state);
                    }
                }
                Err(e) => warn!(%domain, error = %e, "AD sync: looking up users not returned failed; they stay as they are"),
            }
        }
    }
    let gone: Vec<(i64, &str)> = wanted
        .values()
        .flatten()
        .filter(|(id, _)| matches!(out.get(id), Some(Elsewhere::Gone)))
        .map(|(id, guid)| (*id, guid.as_str()))
        .collect();
    let mut undecided = None;
    if !gone.is_empty() {
        match search_catalog(auth, sync, &gone).await {
            Ok(there) => {
                for (id, guid) in &gone {
                    if let Some(d) = there.get(*guid) {
                        out.insert(*id, Elsewhere::Present { disabled: *d });
                    }
                }
            }
            Err(catalog) => {
                let why = match forest_domains(&mut ldap, sync).await {
                    Ok(1) => None,
                    Ok(n) => Some(format!("the forest has {n} domains and the global catalog cannot be searched ({catalog})")),
                    Err(e) => Some(format!("the global catalog cannot be searched ({catalog}) and the domains of the forest cannot be read ({e})")),
                };
                if let Some(why) = why {
                    for (id, _) in &gone {
                        out.remove(id);
                    }
                    warn!(mailboxes = gone.len(), "AD sync: cannot tell whether users not found in their domain are gone, so no mailbox is disconnected or purged: {why}");
                    undecided = Some((gone.len(), why));
                }
            }
        }
    }
    let _ = ldap.unbind().await;
    Ok((out, undecided))
}

/// The users among `wanted` that the global catalog has: `objectGUID` and whether the account is disabled.
async fn search_catalog(auth: &LdapAuth, sync: &LdapSync, wanted: &[(i64, &str)]) -> Result<HashMap<String, Option<bool>>, String> {
    let mut gc = auth.catalog_connection().await.map_err(|e| e.to_string())?;
    let mut there = HashMap::new();
    for chunk in wanted.chunks(GUID_BATCH) {
        let filter = guid_filter(chunk.iter().map(|(_, g)| *g));
        let attrs = ["objectGUID", "userAccountControl"].map(str::to_owned).to_vec();
        // The empty base: every domain the catalog holds.
        for e in search_paged(&mut gc, "", &filter, attrs, sync.page_size).await? {
            if let Some(guid) = e.guid() {
                there.insert(guid, account_disabled(e.first("useraccountcontrol")));
            }
        }
    }
    let _ = gc.unbind().await;
    Ok(there)
}

/// How many domains the forest has: the `crossRef` objects with a NetBIOS name in the configuration partition.
async fn forest_domains(ldap: &mut ldap3::Ldap, sync: &LdapSync) -> Result<usize, String> {
    let root = tokio::time::timeout(SEARCH_TIMEOUT, ldap.search("", Scope::Base, "(objectClass=*)", vec!["configurationNamingContext"]))
        .await
        .map_err(|_| "search timed out".to_owned())?
        .and_then(|r| r.success())
        .map_err(|e| e.to_string())?;
    let Some(entry) = root.0.into_iter().next() else {
        return Err("the server has no RootDSE".to_owned());
    };
    let entry = parse_entry(entry)?;
    let config = entry.first("configurationnamingcontext").ok_or("RootDSE names no configuration partition")?;
    let base = format!("CN=Partitions,{config}");
    let filter = "(&(objectClass=crossRef)(nETBIOSName=*))";
    match search_paged(ldap, &base, filter, vec!["dnsRoot".to_owned()], sync.page_size).await?.len() {
        0 => Err("no domain is listed".to_owned()),
        n => Ok(n),
    }
}

fn user_rec(e: &Entry, map: &BTreeMap<String, String>) -> UserRec {
    let (primary, aliases) = addresses(e);
    let mut values = BTreeMap::new();
    for (name, ldap_attr) in map {
        let v = e.first(&ldap_attr.to_ascii_lowercase()).map(|s| {
            if name == attrs::MANAGER {
                norm_dn(s)
            } else {
                s.chars().take(1024).collect()
            }
        });
        values.insert(name.clone(), v);
    }
    values.insert(attrs::OBJECT_SID.to_owned(), e.sid_str());
    for name in [attrs::SAM_ACCOUNT_NAME, attrs::PWD_LAST_SET] {
        let ldap = if name == attrs::PWD_LAST_SET { "pwdlastset" } else { "samaccountname" };
        values.insert(name.to_owned(), e.first(ldap).map(|v| v.chars().take(256).collect()));
    }
    let x500 = x500_addresses(e, primary.as_deref());
    values.insert(
        attrs::X500_ADDRESSES.to_owned(),
        (!x500.is_empty()).then(|| x500.join("\n")),
    );
    values.insert(FORWARDING_SMTP_ADDRESS.to_owned(), forwarding_smtp_address(e));
    values.insert(DELIVER_TO_MAILBOX_AND_FORWARD.to_owned(), deliver_and_redirect(e));
    UserRec {
        dn: e.dn.clone(),
        guid: e.guid(),
        primary,
        aliases,
        display: e.first("displayname").map(str::to_owned),
        hidden: e
            .first("msexchhidefromaddresslists")
            .is_some_and(|v| v.eq_ignore_ascii_case("true")),
        member_of: e.all("memberof").iter().map(|d| norm_dn(d)).collect(),
        kind: e
            .first("msexchrecipienttypedetails")
            .and_then(|v| v.parse::<u64>().ok())
            .and_then(kind_of_details),
        sid: e.sid(),
        primary_group: e.first("primarygroupid").and_then(|v| v.parse().ok()),
        values,
        mail_user: details_of(e) == Some(RTD_MAIL_USER),
        disabled: account_disabled(e.first("useraccountcontrol")),
        alt_recipient: e.first("altrecipient").map(norm_dn),
        thumbnail: thumbnail_of(e),
    }
}

// ADRecipientSchema.ForwardingSmtpAddress reads it back and ADRecipient.ForwardingSmtpAddressSetter only stores an
// SmtpProxyAddress. Kept like Set-Mailbox keeps it: the address without its `smtp:` prefix.
fn forwarding_smtp_address(e: &Entry) -> Option<String> {
    let v = e.first("msexchgenericforwardingaddress")?;
    let (prefix, address) = v.split_once(':').unwrap_or(("", v));
    let address = address.trim();
    if (prefix.is_empty() || prefix.eq_ignore_ascii_case("smtp")) && clean_address(address).is_some() {
        Some(address.to_owned())
    } else {
        warn!(dn = %e.dn, value = %v, "AD sync: msExchGenericForwardingAddress is not an SMTP address, ignored");
        None
    }
}

// Kept
// like Set-Mailbox keeps it ("true"); false is the absent value.
fn deliver_and_redirect(e: &Entry) -> Option<String> {
    e.first("deliverandredirect")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        .then(|| "true".to_owned())
}

const UF_ACCOUNTDISABLE: i64 = 0x2;

/// Whether a `userAccountControl` value (a 32-bit integer in decimal, which some servers send signed) disables the user.
pub(crate) fn account_disabled(v: Option<&str>) -> Option<bool> {
    v.and_then(|v| v.trim().parse::<i64>().ok())
        .map(|n| n & UF_ACCOUNTDISABLE != 0)
}

const RTD_MAIL_USER: u64 = 0x80;

fn details_of(e: &Entry) -> Option<u64> {
    e.first("msexchrecipienttypedetails")
        .and_then(|v| v.parse::<u64>().ok())
}

/// The external address of a contact or mail user: `targetAddress` (`SMTP:a@b`), else the primary SMTP address.
fn external_address(e: &Entry) -> Option<String> {
    e.first("targetaddress")
        .and_then(|t| t.split_once(':'))
        .filter(|(prefix, _)| prefix.eq_ignore_ascii_case("smtp"))
        .and_then(|(_, a)| clean_address(a))
        .or_else(|| addresses(e).0)
}

fn contact_rec(e: &Entry, map: &BTreeMap<String, String>, mail_user: bool) -> Option<ContactRec> {
    let address = external_address(e)?;
    let mut r = user_rec(e, map);
    // Only a mailbox signs in here.
    r.values.remove(attrs::SAM_ACCOUNT_NAME);
    r.values.remove(attrs::PWD_LAST_SET);
    for (name, attr) in [(attrs::ALIAS, "mailnickname"), (attrs::NAME, "cn")] {
        r.values.insert(
            name.to_owned(),
            e.first(attr).map(|v| v.chars().take(1024).collect()),
        );
    }
    // The x500 addresses follow the external address, as the derived legacyExchangeDN does for a recipient.
    let x500 = x500_addresses(e, Some(&address));
    r.values.insert(
        attrs::X500_ADDRESSES.to_owned(),
        (!x500.is_empty()).then(|| x500.join("\n")),
    );
    // The other SMTP proxy addresses of the contact (they resolve it like the external address does).
    let aliases = contact_aliases(e, &address);
    r.values.insert(CONTACT_ALIASES.to_owned(), (!aliases.is_empty()).then(|| aliases.join("\n")));
    Some(ContactRec {
        dn: e.dn.clone(),
        guid: r.guid,
        display: r
            .display
            .or_else(|| e.first("cn").map(str::to_owned))
            .unwrap_or_else(|| first_rdn_value(&e.dn)),
        address,
        mail_user,
        hidden: r.hidden,
        values: r.values,
    })
}

/// The contact attribute holding the SMTP proxy addresses besides the external address (newline separated); the
/// directory snapshot lists them in `EmailAddresses` and resolves them.
use ex_directory::CONTACT_SMTP_ALIASES as CONTACT_ALIASES;

/// The SMTP addresses of `proxyAddresses` / `mail` other than the contact's address, as many as fit an attribute value.
fn contact_aliases(e: &Entry, address: &str) -> Vec<String> {
    let (primary, aliases) = addresses(e);
    let mut out: Vec<String> = Vec::new();
    let mut len = 0usize;
    for a in primary.into_iter().chain(aliases) {
        if a.eq_ignore_ascii_case(address) || out.contains(&a) {
            continue;
        }
        if len + a.len() + 1 > 1024 {
            break;
        }
        len += a.len() + 1;
        out.push(a);
    }
    out
}

fn first_rdn_value(dn: &str) -> String {
    dn.split(',')
        .next()
        .and_then(|r| r.split_once('='))
        .map(|(_, v)| v.trim().to_owned())
        .unwrap_or_default()
}

/// The DNs of the values of the given attributes, normalised, once each.
fn dn_list(e: &Entry, names: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in names {
        for v in e.all(n) {
            let d = norm_dn(v);
            if !d.is_empty() && !out.contains(&d) {
                out.push(d);
            }
        }
    }
    out
}

fn group_rec(e: &Entry, members: Vec<String>, dynamic: bool) -> GroupRec {
    let (primary, aliases) = addresses(e);
    let name = e
        .first("samaccountname")
        .or(e.first("cn"))
        .map(str::to_owned)
        .unwrap_or_else(|| first_rdn_value(&e.dn));
    let security = e
        .first("grouptype")
        .and_then(|g| g.parse::<i64>().ok())
        .is_some_and(|g| (g as i32) < 0);
    let x500 = x500_addresses(e, primary.as_deref());
    GroupRec {
        dn: e.dn.clone(),
        display: e.first("displayname").or(e.first("cn")).map(str::to_owned).unwrap_or_else(|| name.clone()),
        name,
        primary,
        aliases,
        security,
        hidden: e.first("msexchhidefromaddresslists").is_some_and(|v| v.eq_ignore_ascii_case("true")),
        require_auth: e.first("msexchrequireauthtosendto").is_some_and(|v| v.eq_ignore_ascii_case("true")),
        members,
        x500,
        sid: e.sid(),
        owners: dn_list(e, &["managedby", "msexchcomanagedbylink"]),
        accept: dn_list(e, &["authorig", "dlmemsubmitperms"]),
        reject: dn_list(e, &["unauthorig", "dlmemrejectperms"]),
        // Expansion (`ADDynamicGroup.Expand`) searches the container with the
        // LDAP filter; exmail has no LDAP evaluator, it evaluates the OPATH form Exchange keeps next to it.
        dynamic: dynamic.then(|| {
            let filter = e.first("msexchqueryfilter").unwrap_or_default().to_owned();
            if filter.is_empty() {
                warn!(group = %e.dn, ldap_filter = e.first("msexchdynamicdlfilter").is_some(), "AD sync: dynamic group has no msExchQueryFilter; it expands to nothing");
            }
            DynamicRec { filter, container: e.first("msexchdynamicdlbasedn").map(str::to_owned) }
        }),
    }
}

async fn fetch(auth: &LdapAuth, sync: &LdapSync) -> Result<Fetched, String> {
    let cfg = auth.config();
    let base = sync
        .base_dn
        .as_deref()
        .or(cfg.base_dn.as_deref())
        .ok_or("no base_dn")?
        .to_owned();
    let map = attribute_map(sync);
    let mut ldap = auth.sync_connection().await.map_err(|e| e.to_string())?;
    let result = async {
        let mut user_attrs: Vec<String> = [
            "objectGUID",
            "mail",
            "proxyAddresses",
            "displayName",
            "msExchHideFromAddressLists",
            "memberOf",
            "msExchRecipientTypeDetails",
            "objectSid",
            "sAMAccountName",
            "pwdLastSet",
            "primaryGroupID",
            "userAccountControl",
            "legacyExchangeDN",
            "targetAddress",
            "mailNickname",
            "cn",
            "altRecipient",
            "msExchGenericForwardingAddress",
            "deliverAndRedirect",
            "thumbnailPhoto",
        ]
        .map(str::to_owned)
        .to_vec();
        user_attrs.extend(map.values().cloned());
        user_attrs.sort_by_key(|a| a.to_ascii_lowercase());
        user_attrs.dedup_by_key(|a| a.to_ascii_lowercase());
        let user_filter = sync.user_filter.as_deref().unwrap_or(DEFAULT_USER_FILTER);
        let users = search_paged(
            &mut ldap,
            &base,
            user_filter,
            user_attrs.clone(),
            sync.page_size,
        )
        .await
        .map_err(|e| format!("reading users: {e}"))?;

        let group_filter = sync
            .group_filter
            .as_deref()
            .unwrap_or(if sync.sync_security_groups {
                ALL_GROUPS_FILTER
            } else {
                DEFAULT_GROUP_FILTER
            });
        let group_attrs = [
            "objectGUID",
            "sAMAccountName",
            "cn",
            "displayName",
            "mail",
            "proxyAddresses",
            "groupType",
            "msExchHideFromAddressLists",
            "msExchRequireAuthToSendTo",
            "legacyExchangeDN",
            "member",
            "objectSid",
            "managedBy",
            "msExchCoManagedByLink",
            "authOrig",
            "unauthOrig",
            "dLMemSubmitPerms",
            "dLMemRejectPerms",
        ]
        .map(str::to_owned)
        .to_vec();
        let groups = search_paged(&mut ldap, &base, group_filter, group_attrs, sync.page_size)
            .await
            .map_err(|e| format!("reading groups: {e}"))?;

        let contacts = search_paged(
            &mut ldap,
            &base,
            CONTACT_FILTER,
            user_attrs.clone(),
            sync.page_size,
        )
        .await
        .map_err(|e| format!("reading contacts: {e}"))?;

        let mut dn_address = HashMap::new();
        let mut user_recs = Vec::with_capacity(users.len());
        for e in &users {
            let r = user_rec(e, &map);
            if let Some(a) = &r.primary {
                dn_address.insert(norm_dn(&r.dn), a.clone());
            }
            user_recs.push(r);
        }
        let mut contact_recs: Vec<ContactRec> = Vec::new();
        for e in &contacts {
            if let Some(a) = addresses(e).0 {
                dn_address.entry(norm_dn(&e.dn)).or_insert(a);
            }
            contact_recs.extend(contact_rec(e, &map, false));
        }
        // A mail user: its mailbox is elsewhere (`targetAddress`); `apply` keeps it when an exmail mailbox exists.
        for e in &users {
            if details_of(e) == Some(RTD_MAIL_USER) {
                contact_recs.extend(contact_rec(e, &map, true));
            }
        }
        let mut group_recs = Vec::with_capacity(groups.len());
        for e in &groups {
            let members = group_members(&mut ldap, e, auth.op_timeout()).await?;
            group_recs.push(group_rec(e, members, false));
        }
        // Dynamic distribution groups are `msExchDynamicDistributionList`, not `group`: no members to read.
        let dyn_attrs = [
            "objectGUID",
            "cn",
            "displayName",
            "mail",
            "proxyAddresses",
            "msExchHideFromAddressLists",
            "msExchRequireAuthToSendTo",
            "legacyExchangeDN",
            "managedBy",
            "msExchCoManagedByLink",
            "authOrig",
            "unauthOrig",
            "dLMemSubmitPerms",
            "dLMemRejectPerms",
            "msExchQueryFilter",
            "msExchDynamicDLFilter",
            "msExchDynamicDLBaseDN",
        ]
        .map(str::to_owned)
        .to_vec();
        let dynamics = search_paged(
            &mut ldap,
            &base,
            DYNAMIC_GROUP_FILTER,
            dyn_attrs,
            sync.page_size,
        )
        .await
        .map_err(|e| format!("reading dynamic groups: {e}"))?;
        for e in &dynamics {
            group_recs.push(group_rec(e, Vec::new(), true));
        }
        // Exchange does not list the primary group among `member`: a user belongs to it by `primaryGroupID` (the RID of
        // the group in the user's own domain).
        let mut by_sid: HashMap<(Vec<u8>, u32), usize> = HashMap::new();
        for (i, g) in group_recs.iter().enumerate() {
            if let Some(k) = g.sid.clone() {
                by_sid.insert(k, i);
            }
        }
        for u in &user_recs {
            if let (Some((prefix, _)), Some(pg)) = (&u.sid, u.primary_group)
                && let Some(i) = by_sid.get(&(prefix.clone(), pg))
            {
                group_recs[*i].members.push(u.dn.clone());
            }
        }
        Ok::<_, String>(Fetched {
            users: user_recs,
            contacts: contact_recs,
            groups: group_recs,
            dn_address,
            elsewhere: HashMap::new(),
        })
    }
    .await;
    let _ = ldap.unbind().await;
    result
}

// ------------------------------------------------------------------------------------------------ writing

/// Runs one synchronisation. With `dry_run` nothing is written (the summary says what would be).
pub(crate) async fn run(
    auth: &LdapAuth,
    store: &Store,
    sync: &LdapSync,
    domains: &[String],
    dry_run: bool,
) -> Result<SyncSummary, SyncError> {
    let mut fetched = fetch(auth, sync).await.map_err(SyncError::Directory)?;
    let (elsewhere, undecided) = look_up_absent(auth, store, sync, &fetched.users).await?;
    fetched.elsewhere = elsewhere;
    let mut s = SyncSummary {
        dry_run,
        users_seen: fetched.users.len(),
        groups_seen: fetched.groups.len(),
        contacts_seen: fetched.contacts.len(),
        missing_undecided: undecided,
        ..Default::default()
    };
    apply(store, sync, domains, dry_run, fetched, &mut s).await?;
    if !dry_run {
        let _ = store
            .set_dir_meta("ad.sync.last", Some(&chrono_now()))
            .await;
        let _ = store.set_dir_meta("ad.sync.error", None).await;
    }
    Ok(s)
}

fn chrono_now() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        .to_string()
}

fn in_domains(address: &str, domains: &[String]) -> bool {
    address
        .rsplit_once('@')
        .is_some_and(|(_, d)| domains.iter().any(|x| x.eq_ignore_ascii_case(d)))
}

async fn apply(
    store: &Store,
    sync: &LdapSync,
    domains: &[String],
    dry: bool,
    f: Fetched,
    s: &mut SyncSummary,
) -> Result<(), SyncError> {
    // ---- mailboxes whose user is gone, or back
    let mut users = f.users;
    users.sort_by(|a, b| a.dn.cmp(&b.dn));
    // AD users whose disconnected mailbox cannot be connected now (or, in a dry run, would be): they get no new one.
    let waiting = sync_gone(store, domains, dry, &users, &f.elsewhere, s).await?;
    // ---- users
    let profiles: HashMap<i64, ex_store::AccountProfile> = store
        .account_profiles()
        .await?
        .into_iter()
        .map(|p| (p.id, p))
        .collect();
    let by_guid: HashMap<&str, i64> = profiles
        .values()
        .filter(|p| p.source == Source::Ad)
        .filter_map(|p| Some((p.ad_guid.as_deref()?, p.id)))
        .collect();
    // Normalised AD DN -> account, for resolving members and managers.
    let mut dn_account: HashMap<String, i64> = profiles
        .values()
        .filter_map(|p| Some((norm_dn(p.ad_dn.as_deref()?), p.id)))
        .collect();
    // Disabled or removed mailboxes: in Exchange the user has no mailbox attributes any more, so none is made again.
    let without = store.ad_without_mailbox().await?;
    // The AD-owned mailboxes (`None`: one a dry run would create) with their stored forwarding settings, for
    // `sync_forwarding`; the normalised DNs of the users a dry run would give a mailbox.
    let mut synced: Vec<(&UserRec, Option<i64>, HashMap<String, ex_store::Attr>)> = Vec::new();
    let mut would_create: HashSet<String> = HashSet::new();

    for u in &users {
        if u.guid.as_deref().is_some_and(|g| (without.contains(g) || waiting.contains(g)) && !by_guid.contains_key(g)) {
            continue;
        }
        let found = match u.guid.as_deref().and_then(|g| by_guid.get(g)) {
            Some(id) => Some(*id),
            None => match &u.primary {
                Some(a) => match store.account_by_address(a).await? {
                    Some(acc) => Some(acc.id),
                    None => {
                        let mut hit = None;
                        for al in &u.aliases {
                            if let Some(acc) = store.account_by_address(al).await? {
                                hit = Some(acc.id);
                                break;
                            }
                        }
                        hit
                    }
                },
                None => None,
            },
        };
        let id = match found {
            Some(id) => {
                let Some(p) = profiles.get(&id) else { continue };
                if p.kind == AccountKind::Public {
                    continue;
                }
                // Another AD user's mailbox (found by address): a user deleted and made again is a new one, which in
                // Exchange has no claim to the old mailbox.
                if p.source == Source::Ad && p.ad_guid.is_some() && p.ad_guid != u.guid {
                    s.conflicts += 1;
                    warn!(dn = %u.dn, account = id, "AD sync: the mailbox at this address belongs to another AD user");
                    continue;
                }
                dn_account.insert(norm_dn(&u.dn), id);
                if p.source != Source::Ad {
                    if !sync.adopt_existing {
                        continue;
                    }
                    s.accounts_adopted += 1;
                    info!(dn = %u.dn, "AD sync: adopting existing mailbox");
                }
                if let Some(k) = u.kind
                    && k != p.kind
                {
                    if !dry {
                        store.set_account_kind(id, k).await?;
                    }
                    s.accounts_updated += 1;
                }
                if p.source != Source::Ad
                    || p.ad_guid != u.guid
                    || p.ad_dn.as_deref() != Some(u.dn.as_str())
                {
                    if !dry {
                        store
                            .set_account_source(id, Source::Ad, u.guid.as_deref(), Some(&u.dn))
                            .await?;
                    }
                    if p.source == Source::Ad {
                        s.accounts_updated += 1;
                    }
                }
                id
            }
            None => {
                // A mail user has its mailbox elsewhere: it is a MailUser recipient (`sync_contacts`), not a mailbox.
                if u.mail_user {
                    continue;
                }
                let wanted = match &sync.create_mailboxes {
                    CreateMailboxes::Off => false,
                    CreateMailboxes::All => true,
                    CreateMailboxes::Group(dn) => u.member_of.contains(&norm_dn(dn)),
                };
                let Some(addr) = u
                    .primary
                    .as_ref()
                    .filter(|a| wanted && in_domains(a, domains))
                else {
                    if wanted && let Some(a) = &u.primary {
                        warn!(dn = %u.dn, address = %a, "AD sync: not creating a mailbox, the address is not in a configured domain");
                    }
                    continue;
                };
                if store.address_in_use(addr).await? {
                    s.conflicts += 1;
                    continue;
                }
                s.accounts_created += 1;
                if dry {
                    would_create.insert(norm_dn(&u.dn));
                    synced.push((u, None, HashMap::new()));
                    continue;
                }
                let name = u.display.clone().unwrap_or_else(|| first_rdn_value(&u.dn));
                let kind = u.kind.unwrap_or(AccountKind::User);
                let acc = store.create_account_kind(addr, &name, kind, None).await?;
                if kind == AccountKind::User {
                    crate::set_auth_setting(
                        store,
                        acc.id,
                        &AuthSetting {
                            source: AuthSource::Ldap,
                            ldap_login: None,
                        },
                    )
                    .await
                    .map_err(|e| SyncError::Directory(e.to_string()))?;
                }
                store
                    .set_account_source(acc.id, Source::Ad, u.guid.as_deref(), Some(&u.dn))
                    .await?;
                dn_account.insert(norm_dn(&u.dn), acc.id);
                acc.id
            }
        };
        if dry && found.is_none() {
            continue;
        }
        let forwarding = sync_user(store, u, id, &profiles, &dn_account, &f.dn_address, dry, s).await?;
        synced.push((u, Some(id), forwarding));
    }
    // ---- mail contacts and mail users
    let dn_contact = sync_contacts(store, &f.contacts, &f.dn_address, &dn_account, dry, s).await?;

    // ---- groups
    let dn_group = sync_groups(
        store,
        &f.groups,
        &f.dn_address,
        &dn_account,
        &dn_contact,
        dry,
        s,
    )
    .await?;

    // ---- forwarding, once every recipient it may name exists
    let dns = DnMaps {
        account: &dn_account,
        contact: &dn_contact,
        group: &dn_group,
        address: &f.dn_address,
        would_create: &would_create,
    };
    sync_forwarding(store, &synced, &dns, dry, s).await
}

/// Disconnects the mailboxes whose AD user is gone, and connects again (or destroys, once `MailboxRetention` has
/// passed) those disconnected for that before. Returns the `objectGUID`s of users who are there but whose mailbox is
/// still disconnected.
///
/// "Gone" is only what a successful search of the user's whole domain by `objectGUID` does not return: nothing is
/// decided from a failed search, and nothing when the answer looks wrong as a whole.
// An AD object that is not found disables the
// mailbox at once (DeletedOn = now); a failed read (GetMailboxInfoFromAD false) changes nothing; a disabled mailbox
// whose object is there is reconnected, else hard deleted when DeletedOn + MailboxRetentionPeriod has passed.
async fn sync_gone(
    store: &Store,
    domains: &[String],
    dry: bool,
    users: &[UserRec],
    elsewhere: &HashMap<i64, Elsewhere>,
    s: &mut SyncSummary,
) -> Result<HashSet<String>, SyncError> {
    // A mail user's mailbox is elsewhere (its `homeMDB` is not this database), so it does not count here.
    let by_guid: HashMap<&str, &UserRec> = users.iter().filter_map(|u| Some((u.guid.as_deref()?, u))).collect();
    let ad: Vec<ex_store::AccountProfile> = store
        .account_profiles()
        .await?
        .into_iter()
        .filter(|p| p.source == Source::Ad && p.kind != AccountKind::Public)
        .collect();
    let mut present = 0;
    let mut gone = Vec::new();
    for p in &ad {
        if p.ad_guid.as_deref().is_some_and(|g| by_guid.contains_key(g)) {
            present += 1;
            continue;
        }
        match elsewhere.get(&p.id) {
            Some(Elsewhere::Present { disabled }) => {
                present += 1;
                if !dry && store.attrs(p.id).await?.iter().any(|a| a.name == AD_MISSING) {
                    store.sync_attr(p.id, AD_MISSING, None).await?;
                    info!(account = p.id, "AD sync: the AD user is there; sign-in allowed again");
                }
                if let Some(d) = *disabled
                    && p.ad_disabled != d
                {
                    if !dry {
                        store.set_account_ad_disabled(p.id, d).await?;
                        info!(account = p.id, disabled = d, "AD sync: the AD user's account was {}", if d { "disabled" } else { "enabled" });
                    }
                    s.accounts_updated += 1;
                }
            }
            Some(Elsewhere::Gone) => gone.push(p.id),
            None => {}
        }
    }
    // Losing the right to read part of the directory looks like deletion: a run that would take away nearly every AD
    // mailbox, or most of them at once, takes none, and destroys none either.
    let held = users.is_empty() || (gone.len() > 1 && (present == 0 || (gone.len() > 3 && gone.len() * 2 > ad.len())));
    if held {
        if !gone.is_empty() {
            s.missing_held = gone.len();
            warn!(missing = gone.len(), ad_mailboxes = ad.len(), "AD sync: too many AD users look deleted at once; no mailbox is disconnected. Check base_dn and the service account's read rights");
            if dry {
                for &id in &gone {
                    let address = store.account(id).await?.primary_address;
                    s.missing_held_addresses.push(address);
                }
            }
        }
        gone.clear();
    }
    for id in gone {
        let acc = store.account(id).await?;
        s.accounts_missing += 1;
        if dry {
            s.missing.push(acc.primary_address);
            continue;
        }
        let legal_hold = store.hold(id).await?.litigation;
        store.disconnect_mailbox(id, Disconnect::Missing).await?;
        warn!(
            account = id,
            address = %acc.primary_address,
            name = %acc.display_name,
            litigation_hold = legal_hold,
            "AD sync: the AD user is gone; the mailbox is disconnected and will be purged when MailboxRetention has passed unless the user comes back"
        );
    }

    // Those disconnected for that before (and, unless this is a dry run, by this run).
    let mut waiting = HashSet::new();
    let linked: HashSet<String> = store.account_profiles().await?.into_iter().filter_map(|p| p.ad_guid).collect();
    for m in store.disconnected_mailboxes().await? {
        let Some(guid) = m.ad_guid.clone().filter(|_| m.missing && m.kind != "archive") else { continue };
        if linked.contains(&guid) {
            continue;
        }
        let user = by_guid.get(guid.as_str()).filter(|u| !u.mail_user);
        let there = user.is_some() || matches!(elsewhere.get(&m.id), Some(Elsewhere::Present { .. }));
        if !there {
            let gone = by_guid.contains_key(guid.as_str()) || matches!(elsewhere.get(&m.id), Some(Elsewhere::Gone));
            if gone && !held && store.purge_missing(&m, dry).await? {
                s.accounts_purged += 1;
            }
            continue;
        }
        // The user's address now, else the one the mailbox had.
        let mut address = None;
        let current = user.and_then(|u| u.primary.as_deref()).filter(|a| in_domains(a, domains));
        for a in current.into_iter().chain([m.address.as_str()]) {
            if !store.address_in_use(a).await? {
                address = Some(a.to_owned());
                break;
            }
        }
        let Some(address) = address else {
            waiting.insert(guid);
            s.conflicts += 1;
            warn!(address = %m.address, name = %m.display_name, "AD sync: the AD user is back but another recipient has the address; the mailbox stays disconnected (and is kept)");
            continue;
        };
        s.accounts_reconnected += 1;
        if dry {
            waiting.insert(guid);
            continue;
        }
        store.reconnect_returned(m.id, &address, &m.display_name).await?;
        if let Some(Elsewhere::Present { disabled: Some(d) }) = elsewhere.get(&m.id) {
            store.set_account_ad_disabled(m.id, *d).await?;
        }
        warn!(account = m.id, address = %address, name = %m.display_name, litigation_hold = m.held, "AD sync: the AD user is back; the mailbox is connected again");
    }
    Ok(waiting)
}

/// Writes the AD mail contacts and mail users; returns normalised DN -> contact id (negative: one a dry run would create).
async fn sync_contacts(
    store: &Store,
    contacts: &[ContactRec],
    dn_address: &HashMap<String, String>,
    dn_account: &HashMap<String, i64>,
    dry: bool,
    s: &mut SyncSummary,
) -> Result<HashMap<String, i64>, SyncError> {
    let existing: Vec<ex_store::Contact> = store
        .contacts()
        .await?
        .into_iter()
        .filter(|c| c.source == Source::Ad)
        .collect();
    let mut matched: HashSet<i64> = HashSet::new();
    let mut dn_contact: HashMap<String, i64> = HashMap::new();
    let mut claimed: HashSet<String> = HashSet::new();
    let mut placeholder = 0i64;
    let mut sorted: Vec<&ContactRec> = contacts.iter().collect();
    sorted.sort_by(|a, b| a.dn.cmp(&b.dn));
    for c in sorted {
        let ndn = norm_dn(&c.dn);
        // A contact moved or renamed in AD keeps its exmail contact (and its group memberships): match by GUID, DN, address.
        let cur = existing
            .iter()
            .find(|e| {
                !matched.contains(&e.id)
                    && c.guid.is_some()
                    && e.ad_guid.as_deref() == c.guid.as_deref()
            })
            .or_else(|| {
                existing.iter().find(|e| {
                    !matched.contains(&e.id)
                        && e.ad_dn.as_deref().is_some_and(|d| norm_dn(d) == ndn)
                })
            })
            .or_else(|| {
                existing.iter().find(|e| {
                    !matched.contains(&e.id) && e.address.eq_ignore_ascii_case(&c.address)
                })
            });
        let id = match cur {
            Some(cur) => {
                matched.insert(cur.id);
                let mut changed = false;
                let address = (!cur.address.eq_ignore_ascii_case(&c.address)).then_some(&c.address);
                let address = match address {
                    Some(a) if claimed.contains(a) || store.address_in_use(a).await? => {
                        warn!(dn = %c.dn, address = %a, "AD sync: contact address already used by another recipient, kept");
                        s.conflicts += 1;
                        None
                    }
                    other => other,
                };
                claimed.insert(address.unwrap_or(&cur.address).to_ascii_lowercase());
                if address.is_some() || cur.display_name != c.display || cur.hidden != c.hidden {
                    if !dry {
                        store
                            .update_contact(
                                cur.id,
                                address.map(String::as_str),
                                Some(&c.display),
                                Some(c.hidden),
                            )
                            .await?;
                    }
                    changed = true;
                }
                if cur.ad_guid != c.guid || cur.ad_dn.as_deref() != Some(c.dn.as_str()) {
                    if !dry {
                        store
                            .set_contact_ad(cur.id, c.guid.as_deref(), &c.dn)
                            .await?;
                    }
                    changed = true;
                }
                if changed {
                    s.contacts_updated += 1;
                }
                cur.id
            }
            None => {
                if claimed.contains(&c.address) || store.address_in_use(&c.address).await? {
                    // A local recipient (or another AD object) owns the address: never overwritten.
                    warn!(dn = %c.dn, address = %c.address, "AD sync: address already used by another recipient, contact not synchronised");
                    s.conflicts += 1;
                    continue;
                }
                claimed.insert(c.address.clone());
                s.contacts_added += 1;
                if dry {
                    placeholder -= 1;
                    dn_contact.insert(ndn, placeholder);
                    continue;
                }
                let new = store
                    .create_contact_ad(
                        &c.address,
                        &c.display,
                        c.mail_user,
                        c.guid.as_deref(),
                        &c.dn,
                    )
                    .await?;
                if c.hidden {
                    store.update_contact(new.id, None, None, Some(true)).await?;
                }
                new.id
            }
        };
        dn_contact.insert(ndn, id);
        sync_contact_attrs(store, c, id, dn_address, dn_account, dry, s).await?;
    }
    // Contacts AD no longer has. An empty answer while contacts exist is more likely a wrong filter: keep them.
    let gone: Vec<&ex_store::Contact> = existing
        .iter()
        .filter(|e| !matched.contains(&e.id))
        .collect();
    if !gone.is_empty() && contacts.is_empty() {
        warn!(
            kept = gone.len(),
            "AD sync: AD returned no contacts; keeping the synchronised contacts"
        );
    } else {
        for e in gone {
            s.contacts_removed += 1;
            if !dry {
                store.delete_contact(e.id).await?;
            }
        }
    }
    Ok(dn_contact)
}

/// The attributes of a synchronised contact, like `sync_user` does for a mailbox (a value pinned locally stays).
async fn sync_contact_attrs(
    store: &Store,
    c: &ContactRec,
    id: i64,
    dn_address: &HashMap<String, String>,
    dn_account: &HashMap<String, i64>,
    dry: bool,
    s: &mut SyncSummary,
) -> Result<(), SyncError> {
    let current: HashMap<String, ex_store::Attr> = store
        .contact_attrs(id)
        .await?
        .into_iter()
        .map(|a| (a.name.clone(), a))
        .collect();
    for (name, want) in &c.values {
        let want: Option<String> = if name == attrs::MANAGER {
            want.as_ref()
                .and_then(|dn| {
                    dn_address
                        .get(dn)
                        .cloned()
                        .or_else(|| dn_account.get(dn).copied().map(|_| String::new()))
                })
                .filter(|a| !a.is_empty())
        } else {
            want.clone()
        };
        let cur = current.get(name);
        if cur.is_some_and(|x| x.source != Source::Ad) {
            s.attrs_pinned += 1;
            continue;
        }
        match (&want, cur) {
            (Some(w), Some(x)) if *w == x.value => {}
            (Some(w), _) => {
                if !dry {
                    store.sync_contact_attr(id, name, Some(w)).await?;
                }
                s.attrs_set += 1;
            }
            (None, Some(_)) => {
                if !dry {
                    store.sync_contact_attr(id, name, None).await?;
                }
                s.attrs_cleared += 1;
            }
            (None, None) => {}
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn sync_user(
    store: &Store,
    u: &UserRec,
    id: i64,
    profiles: &HashMap<i64, ex_store::AccountProfile>,
    dn_account: &HashMap<String, i64>,
    dn_address: &HashMap<String, String>,
    dry: bool,
    s: &mut SyncSummary,
) -> Result<HashMap<String, ex_store::Attr>, SyncError> {
    let acc = store.account(id).await?;
    let mut changed = false;
    if let Some(d) = &u.display
        && *d != acc.display_name
    {
        if !dry {
            store.set_display_name(id, d).await?;
        }
        changed = true;
    }
    if let Some(p) = profiles.get(&id)
        && p.hidden != u.hidden
    {
        if !dry {
            store.set_account_hidden(id, u.hidden).await?;
        }
        changed = true;
    }
    // A disabled AD user cannot sign in (Exchange refuses it; AD refuses its password and Kerberos). exmail's own
    // secrets, app passwords, follow it: see `app_password::verify` and `ntlm_candidates`. A mailbox created in this
    // run is not in `profiles` and starts out enabled.
    if let Some(d) = u.disabled
        && profiles.get(&id).is_some_and(|p| p.ad_disabled) != d
    {
        if !dry {
            store.set_account_ad_disabled(id, d).await?;
        }
        info!(dn = %u.dn, disabled = d, "AD sync: the AD user's account was {}", if d { "disabled" } else { "enabled" });
        changed = true;
    }
    // Secondary addresses are added, never removed (a local alias may be among them); the primary address does not move.
    let have: HashSet<String> = store
        .addresses(id)
        .await?
        .into_iter()
        .map(|a| a.to_ascii_lowercase())
        .collect();
    for a in u.aliases.iter().chain(u.primary.iter()) {
        if have.contains(a) || a.eq_ignore_ascii_case(&acc.primary_address) {
            continue;
        }
        if store.address_in_use(a).await? {
            debug!(address = %a, "AD sync: alias already used by another recipient");
            s.conflicts += 1;
            continue;
        }
        if !dry {
            store.add_address(id, a).await?;
        }
        changed = true;
    }
    if changed {
        s.accounts_updated += 1;
    }
    let current: HashMap<String, ex_store::Attr> = store
        .attrs(id)
        .await?
        .into_iter()
        .map(|a| (a.name.clone(), a))
        .collect();
    for (name, want) in &u.values {
        // The manager is stored as the manager's primary address.
        let want: Option<String> = if name == attrs::MANAGER {
            want.as_ref()
                .and_then(|dn| {
                    dn_address
                        .get(dn)
                        .cloned()
                        .or_else(|| dn_account.get(dn).copied().map(|_| String::new()))
                })
                .filter(|a| !a.is_empty())
        } else {
            want.clone()
        };
        let cur = current.get(name);
        if cur.is_some_and(|c| c.source != Source::Ad) {
            s.attrs_pinned += 1;
            continue;
        }
        match (&want, cur) {
            (Some(w), Some(c)) if *w == c.value => {}
            (Some(w), _) => {
                if !dry {
                    store.sync_attr(id, name, Some(w)).await?;
                }
                s.attrs_set += 1;
            }
            (None, Some(_)) => {
                if !dry {
                    store.sync_attr(id, name, None).await?;
                }
                s.attrs_cleared += 1;
            }
            (None, None) => {}
        }
    }
    if current.contains_key(AD_MISSING) && !dry {
        store.sync_attr(id, AD_MISSING, None).await?;
        info!(account = id, "AD sync: the AD user is there; sign-in allowed again");
    }
    // The directory photo (`thumbnailPhoto`): an upload's photo is pinned, an unreadable value changes nothing.
    if let Some(t) = &u.thumbnail {
        match store.photo_sync_ad_thumbnail(id, t.as_deref(), dry).await? {
            ex_store::photo::AdPhotoSync::Added => s.photos_added += 1,
            ex_store::photo::AdPhotoSync::Changed => s.photos_changed += 1,
            ex_store::photo::AdPhotoSync::Removed => s.photos_removed += 1,
            ex_store::photo::AdPhotoSync::Pinned => s.photos_pinned += 1,
            ex_store::photo::AdPhotoSync::Unchanged => {}
        }
    }
    // What `sync_forwarding` needs: the stored forwarding settings as they were before this run.
    Ok(current
        .into_iter()
        .filter(|(n, _)| {
            [
                FORWARDING_ADDRESS,
                FORWARDING_SMTP_ADDRESS,
                DELIVER_TO_MAILBOX_AND_FORWARD,
            ]
            .contains(&n.as_str())
        })
        .collect())
}

/// Normalised AD DN -> exmail recipient, as this run leaves them (negative ids: objects a dry run would create).
struct DnMaps<'a> {
    account: &'a HashMap<String, i64>,
    contact: &'a HashMap<String, i64>,
    group: &'a HashMap<String, i64>,
    /// Primary addresses of AD users and contacts.
    address: &'a HashMap<String, String>,
    /// Users a dry run would give a mailbox.
    would_create: &'a HashSet<String>,
}

/// The exmail recipient of an AD DN, the way group members resolve (`sync_groups`): a synchronised group or contact,
/// the recipient with the object's address, the mailbox of the user. `Ok(None)`: none (yet).
async fn recipient_of_dn(
    store: &Store,
    dn: &str,
    m: &DnMaps<'_>,
    contacts: &HashMap<String, i64>,
) -> Result<Option<Target>, SyncError> {
    if let Some(g) = m.group.get(dn) {
        return Ok(Some(Target::Group(*g)));
    }
    if let Some(c) = m.contact.get(dn) {
        return Ok(Some(Target::Contact(*c)));
    }
    if let Some(addr) = m.address.get(dn) {
        if let Some(a) = store.account_by_address(addr).await? {
            return Ok(Some(Target::Account(a.id)));
        }
        if let Some(c) = contacts.get(addr) {
            return Ok(Some(Target::Contact(*c)));
        }
    }
    Ok(m.account.get(dn).map(|a| Target::Account(*a)))
}

/// ForwardingAddress of the AD-owned mailboxes from `altRecipient`, a DN resolved to the exmail recipient it names. It
/// runs after users, contacts and groups are written: the target may be any of them. ForwardingSmtpAddress and
/// DeliverToMailboxAndForward are ordinary attributes (`sync_user`). A dry run lists every mailbox AD gives forwarding.
async fn sync_forwarding(
    store: &Store,
    synced: &[(&UserRec, Option<i64>, HashMap<String, ex_store::Attr>)],
    m: &DnMaps<'_>,
    dry: bool,
    s: &mut SyncSummary,
) -> Result<(), SyncError> {
    let contacts: HashMap<String, i64> = if synced.iter().any(|(u, ..)| u.alt_recipient.is_some()) {
        store
            .contacts()
            .await?
            .into_iter()
            .map(|c| (c.address.to_ascii_lowercase(), c.id))
            .collect()
    } else {
        HashMap::new()
    };
    for (u, id, current) in synced {
        let pinned = |name: &str| current.get(name).is_some_and(|a| a.source != Source::Ad);
        let target = match &u.alt_recipient {
            Some(dn) => Some(recipient_of_dn(store, dn, m, &contacts).await?),
            None => None,
        };
        // A user a dry run would create is a recipient by then.
        let resolves = |dn: &str, t: &Option<Target>| t.is_some() || m.would_create.contains(dn);
        if dry {
            let smtp = u.values.get(FORWARDING_SMTP_ADDRESS).cloned().flatten();
            let both = u.values.get(DELIVER_TO_MAILBOX_AND_FORWARD).is_some_and(Option::is_some);
            if u.alt_recipient.is_some() || smtp.is_some() || both {
                let pins = [
                    ("ForwardingAddress", FORWARDING_ADDRESS),
                    ("ForwardingSmtpAddress", FORWARDING_SMTP_ADDRESS),
                    ("DeliverToMailboxAndForward", DELIVER_TO_MAILBOX_AND_FORWARD),
                ]
                .into_iter()
                .filter(|(_, n)| pinned(n))
                .map(|(p, _)| p)
                .collect();
                s.forwarding.push(ForwardingPlan {
                    mailbox: u.primary.clone().unwrap_or_else(|| u.dn.clone()),
                    new_mailbox: id.is_none(),
                    forwarding_address: u
                        .alt_recipient
                        .as_ref()
                        .map(|dn| m.address.get(dn).cloned().unwrap_or_else(|| dn.clone())),
                    forwarding_address_resolves: match (&u.alt_recipient, &target) {
                        (Some(dn), Some(t)) => resolves(dn, t),
                        _ => false,
                    },
                    forwarding_smtp_address: smtp,
                    deliver_to_mailbox_and_forward: both,
                    pinned: pins,
                });
            }
        }
        // A value set locally (Set-Mailbox -ForwardingAddress) stays.
        if pinned(FORWARDING_ADDRESS) {
            s.attrs_pinned += 1;
            continue;
        }
        let cur = current.get(FORWARDING_ADDRESS).map(|a| a.value.as_str());
        match (&u.alt_recipient, target) {
            // Cleared in AD.
            (None, _) => {
                if let (Some(id), Some(_)) = (id, cur) {
                    if !dry {
                        store.sync_attr(*id, FORWARDING_ADDRESS, None).await?;
                    }
                    s.attrs_cleared += 1;
                }
            }
            (Some(_), Some(Some(t))) => {
                let want = TargetRef(t).to_string();
                if cur != Some(want.as_str()) {
                    if let (Some(id), false) = (id, dry) {
                        store.sync_attr(*id, FORWARDING_ADDRESS, Some(&want)).await?;
                    }
                    s.attrs_set += 1;
                }
            }
            (Some(dn), _) if dry && m.would_create.contains(dn) => s.attrs_set += 1,
            // Not (yet) an exmail recipient: what is stored stays, the next run tries again.
            (Some(dn), _) => {
                info!(mailbox = %u.dn, target = %dn, "AD sync: the altRecipient of the mailbox has no exmail recipient yet; ForwardingAddress left as it is");
                s.forwarding_unresolved += 1;
            }
        }
    }
    Ok(())
}

/// Returns normalised DN -> group id (negative: a group a dry run would create).
async fn sync_groups(
    store: &Store,
    groups: &[GroupRec],
    dn_address: &HashMap<String, String>,
    dn_account: &HashMap<String, i64>,
    dn_contact: &HashMap<String, i64>,
    dry: bool,
    s: &mut SyncSummary,
) -> Result<HashMap<String, i64>, SyncError> {
    let existing: Vec<ex_store::Group> = store
        .groups()
        .await?
        .into_iter()
        .filter(|g| g.source == Source::Ad)
        .collect();
    let mut matched: HashSet<i64> = HashSet::new();
    // Normalised AD DN -> group id (negative: a group a dry run would create).
    let mut dn_group: HashMap<String, i64> = HashMap::new();
    let mut placeholder = 0i64;
    let mut todo: Vec<(&GroupRec, i64)> = Vec::new();

    let mut sorted: Vec<&GroupRec> = groups.iter().collect();
    sorted.sort_by(|a, b| a.dn.cmp(&b.dn));
    for g in sorted {
        let ndn = norm_dn(&g.dn);
        // A group moved or renamed in AD keeps its exmail group (and the permissions granted to it): match by DN,
        // then by address, then by name.
        let cur = existing
            .iter()
            .find(|e| e.ad_dn.as_deref().is_some_and(|d| norm_dn(d) == ndn))
            .or_else(|| {
                g.primary.as_ref().and_then(|a| {
                    existing.iter().find(|e| {
                        !matched.contains(&e.id)
                            && e.address
                                .as_deref()
                                .is_some_and(|x| x.eq_ignore_ascii_case(a))
                    })
                })
            })
            .or_else(|| {
                existing
                    .iter()
                    .find(|e| !matched.contains(&e.id) && e.name.eq_ignore_ascii_case(&g.name))
            });
        let id = match cur {
            Some(cur) => {
                matched.insert(cur.id);
                update_group(store, g, cur, dry, s).await?;
                cur.id
            }
            None => {
                if store.group_by_name(&g.name).await?.is_some() {
                    warn!(group = %g.name, "AD sync: a group with this name exists locally, not synchronised");
                    s.conflicts += 1;
                    continue;
                }
                let address = match &g.primary {
                    Some(a) if store.address_in_use(a).await? => {
                        warn!(group = %g.name, address = %a, "AD sync: address already used by another recipient, group created without it");
                        s.conflicts += 1;
                        None
                    }
                    other => other.clone(),
                };
                s.groups_added += 1;
                if dry {
                    placeholder -= 1;
                    placeholder
                } else {
                    let new = store
                        .create_group(NewGroup {
                            name: g.name.clone(),
                            address,
                            display_name: g.display.clone(),
                            source: Source::Ad,
                            ad_dn: Some(g.dn.clone()),
                            security: g.security,
                            internal_only: g.require_auth,
                            hidden: g.hidden,
                            filter: g.dynamic.as_ref().map(|d| d.filter.clone()),
                            ..Default::default()
                        })
                        .await?;
                    sync_aliases(store, new.id, g, dry, s).await?;
                    new.id
                }
            }
        };
        dn_group.insert(ndn, id);
        todo.push((g, id));
    }

    // Members, after every group exists (nesting refers to groups by DN).
    let contacts: HashMap<String, i64> = store
        .contacts()
        .await?
        .into_iter()
        .map(|c| (c.address.to_ascii_lowercase(), c.id))
        .collect();
    for (g, id) in &todo {
        let mut want: BTreeSet<Member> = BTreeSet::new();
        for dn in &g.members {
            let n = norm_dn(dn);
            let member = if let Some(gid) = dn_group.get(&n) {
                if gid == id {
                    continue; // a group that lists itself
                }
                Some(Member::Group(*gid))
            } else if let Some(cid) = dn_contact.get(&n) {
                // A synchronised AD contact or mail user.
                Some(Member::Contact(*cid))
            } else if let Some(addr) = dn_address.get(&n) {
                match store.account_by_address(addr).await? {
                    Some(a) => Some(Member::Account(a.id)),
                    None => contacts.get(addr).map(|c| Member::Contact(*c)),
                }
            } else {
                dn_account.get(&n).map(|a| Member::Account(*a))
            };
            match member {
                Some(m) => {
                    want.insert(m);
                }
                None => {
                    debug!(group = %g.name, member = %dn, "AD sync: member has no exmail recipient, skipped");
                    s.members_unresolved += 1;
                }
            }
        }
        let current: Vec<ex_store::GroupMember> = if *id > 0 {
            store.group_members(*id).await?
        } else {
            Vec::new()
        };
        let cur_ad: BTreeSet<Member> = current
            .iter()
            .filter(|m| m.source == Source::Ad)
            .map(|m| m.member)
            .collect();
        let cur_all: BTreeSet<Member> = current.iter().map(|m| m.member).collect();
        let added = want.iter().filter(|m| !cur_all.contains(m)).count();
        let removed = cur_ad.iter().filter(|m| !want.contains(m)).count();
        s.members_added += added;
        s.members_removed += removed;
        if !dry && (added > 0 || removed > 0 || want.iter().any(|m| !cur_ad.contains(m))) {
            let list: Vec<Member> = want.into_iter().collect();
            store.replace_synced_members(*id, &list).await?;
        }
        if *id > 0 {
            sync_group_lists(store, g, *id, &dn_group, dn_address, dn_account, dry, s).await?;
        }
    }

    // Groups AD no longer has. An empty answer while groups exist is more likely a wrong filter than an empty
    // directory: keep them.
    let gone: Vec<&ex_store::Group> = existing
        .iter()
        .filter(|e| !matched.contains(&e.id))
        .collect();
    if !gone.is_empty() && groups.is_empty() {
        warn!(
            kept = gone.len(),
            "AD sync: AD returned no groups; keeping the synchronised groups (check group_filter)"
        );
    } else {
        for e in gone {
            s.groups_removed += 1;
            if !dry {
                store.delete_group(e.id).await?;
            }
        }
    }
    Ok(dn_group)
}

/// A trustee for an AD DN: a synchronised group, or the mailbox of a user. A contact (or an unknown object) cannot be a
/// trustee of a list.
async fn trustee_of_dn(
    store: &Store,
    dn: &str,
    dn_group: &HashMap<String, i64>,
    dn_address: &HashMap<String, String>,
    dn_account: &HashMap<String, i64>,
) -> Result<Option<Trustee>, SyncError> {
    if let Some(g) = dn_group.get(dn) {
        return Ok((*g > 0).then_some(Trustee::Group(*g)));
    }
    if let Some(addr) = dn_address.get(dn)
        && let Some(a) = store.account_by_address(addr).await?
    {
        return Ok(Some(Trustee::Account(a.id)));
    }
    Ok(dn_account.get(dn).map(|a| Trustee::Account(*a)))
}

/// Owner, accept and reject lists of an AD group follow AD as a whole (the lists keep no per-entry source).
#[allow(clippy::too_many_arguments)]
async fn sync_group_lists(
    store: &Store,
    g: &GroupRec,
    id: i64,
    dn_group: &HashMap<String, i64>,
    dn_address: &HashMap<String, String>,
    dn_account: &HashMap<String, i64>,
    dry: bool,
    s: &mut SyncSummary,
) -> Result<(), SyncError> {
    let mut changed = false;
    for (list, dns) in [
        (GroupList::Owner, &g.owners),
        (GroupList::Accept, &g.accept),
        (GroupList::Reject, &g.reject),
    ] {
        let mut want: BTreeSet<Trustee> = BTreeSet::new();
        for dn in dns {
            match trustee_of_dn(store, dn, dn_group, dn_address, dn_account).await? {
                Some(t) => {
                    want.insert(t);
                }
                None => {
                    debug!(group = %g.name, entry = %dn, list = list.as_str(), "AD sync: list entry has no exmail recipient, skipped");
                    s.members_unresolved += 1;
                }
            }
        }
        let current: BTreeSet<Trustee> = store.group_list(id, list).await?.into_iter().collect();
        // An accept list nobody on it resolves would turn "only these senders" into "everybody": keep what is there.
        if list == GroupList::Accept && want.is_empty() && !dns.is_empty() {
            warn!(group = %g.name, "AD sync: no entry of the accepted senders resolves; the list is left as it is");
            continue;
        }
        if want != current {
            if !dry {
                let v: Vec<Trustee> = want.into_iter().collect();
                store.set_group_list(id, list, &v).await?;
            }
            changed = true;
        }
    }
    // The x500 addresses of the group (an AD group's addresses are owned by AD).
    let have = store
        .group_attrs(id)
        .await?
        .into_iter()
        .find(|a| a.name == attrs::X500_ADDRESSES)
        .map(|a| a.value);
    let want = (!g.x500.is_empty()).then(|| g.x500.join("\n"));
    if have != want {
        if !dry {
            match &want {
                Some(v) => store.set_group_attr(id, attrs::X500_ADDRESSES, v).await?,
                None => {
                    store.unset_group_attr(id, attrs::X500_ADDRESSES).await?;
                }
            }
        }
        changed = true;
    }
    // The container of a dynamic group (`RecipientContainer`).
    let have = store
        .group_attrs(id)
        .await?
        .into_iter()
        .find(|a| a.name == attrs::RECIPIENT_CONTAINER)
        .map(|a| a.value);
    let want = g.dynamic.as_ref().and_then(|d| d.container.clone());
    if have != want {
        if !dry {
            match &want {
                Some(v) => {
                    store
                        .set_group_attr(id, attrs::RECIPIENT_CONTAINER, v)
                        .await?
                }
                None => {
                    store
                        .unset_group_attr(id, attrs::RECIPIENT_CONTAINER)
                        .await?;
                }
            }
        }
        changed = true;
    }
    if changed {
        s.group_lists_updated += 1;
    }
    Ok(())
}

async fn update_group(
    store: &Store,
    g: &GroupRec,
    cur: &ex_store::Group,
    dry: bool,
    s: &mut SyncSummary,
) -> Result<(), SyncError> {
    let mut up = GroupUpdate::default();
    let mut changed = false;
    if cur.display_name != g.display {
        up.display_name = Some(g.display.clone());
        changed = true;
    }
    if cur.hidden != g.hidden {
        up.hidden = Some(g.hidden);
        changed = true;
    }
    if cur.internal_only != g.require_auth {
        up.internal_only = Some(g.require_auth);
        changed = true;
    }
    // The filter is AD's (`RecipientFilter`); a group that is no longer dynamic in AD is static again.
    let want_filter = g.dynamic.as_ref().map(|d| d.filter.clone());
    if cur.filter != want_filter {
        up.filter = Some(want_filter);
        changed = true;
    }
    if cur.name != g.name && store.group_by_name(&g.name).await?.is_none() {
        up.name = Some(g.name.clone());
        changed = true;
    }
    let same_addr = match (&cur.address, &g.primary) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, None) => true,
        _ => false,
    };
    if !same_addr {
        match &g.primary {
            Some(a) if store.address_in_use(a).await? => s.conflicts += 1,
            other => {
                up.address = Some(other.clone());
                changed = true;
            }
        }
    }
    if !dry {
        if changed {
            store.update_group(cur.id, up).await?;
        }
        if cur.ad_dn.as_deref() != Some(g.dn.as_str()) {
            store
                .set_group_source(cur.id, Source::Ad, Some(&g.dn))
                .await?;
            changed = true;
        }
    } else if cur.ad_dn.as_deref() != Some(g.dn.as_str()) {
        changed = true;
    }
    if sync_aliases(store, cur.id, g, dry, s).await? {
        changed = true;
    }
    if changed {
        s.groups_updated += 1;
    }
    Ok(())
}

/// Makes the aliases of an AD group the AD proxy addresses (an AD group's addresses are owned by AD).
async fn sync_aliases(
    store: &Store,
    id: i64,
    g: &GroupRec,
    dry: bool,
    s: &mut SyncSummary,
) -> Result<bool, SyncError> {
    let have: BTreeSet<String> = store
        .group_aliases(id)
        .await?
        .into_iter()
        .map(|a| a.to_ascii_lowercase())
        .collect();
    let primary = store
        .group(id)
        .await?
        .address
        .map(|a| a.to_ascii_lowercase());
    let want: BTreeSet<String> = g
        .aliases
        .iter()
        .filter(|a| Some(*a) != primary.as_ref())
        .cloned()
        .collect();
    let mut changed = false;
    for a in have.difference(&want) {
        if !dry {
            store.remove_group_alias(id, a).await?;
        }
        changed = true;
    }
    for a in want.difference(&have) {
        if store.address_in_use(a).await? {
            s.conflicts += 1;
            continue;
        }
        if !dry {
            store.add_group_alias(id, a).await?;
        }
        changed = true;
    }
    Ok(changed)
}

// ------------------------------------------------------------------------------------------------ public entry points

impl LdapAuth {
    /// One synchronisation run (`[ldap.sync]` settings, `domains` = the accepted domains). `dry_run` writes nothing.
    pub async fn sync_directory(
        &self,
        store: &Store,
        domains: &[String],
        dry_run: bool,
    ) -> Result<SyncSummary, SyncError> {
        let Some(sync) = self.config().sync.clone() else {
            return Err(SyncError::Directory(
                "no [ldap.sync] section in the configuration".into(),
            ));
        };
        run(self, store, &sync, domains, dry_run).await
    }
}

/// The background job: a run shortly after start, then every `interval_secs`. A failed run is logged and the last
/// synchronised state stays. Never returns.
pub async fn run_sync_loop(auth: std::sync::Arc<LdapAuth>, store: Store, domains: Vec<String>) {
    let Some(sync) = auth.config().sync.clone() else {
        return;
    };
    tokio::time::sleep(Duration::from_secs(10)).await;
    loop {
        match run(&auth, &store, &sync, &domains, false).await {
            Ok(summary) => info!(?summary, "AD directory sync finished"),
            Err(e) => {
                warn!(error = %e, "AD directory sync failed; keeping the last synchronised state");
                let _ = store
                    .set_dir_meta("ad.sync.error", Some(&e.to_string()))
                    .await;
            }
        }
        tokio::time::sleep(Duration::from_secs(sync.interval_secs.max(60))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_account_control_disabled_bit() {
        // 512 NORMAL_ACCOUNT, 514 = 512 | ACCOUNTDISABLE, 66050 adds DONT_EXPIRE_PASSWORD.
        assert_eq!(account_disabled(Some("512")), Some(false));
        assert_eq!(account_disabled(Some("514")), Some(true));
        assert_eq!(account_disabled(Some("66050")), Some(true));
        assert_eq!(account_disabled(Some("66048")), Some(false));
        assert_eq!(account_disabled(Some("-2147483646")), Some(true), "signed form");
        assert_eq!(account_disabled(None), None);
        assert_eq!(account_disabled(Some("x")), None);
    }

    #[test]
    fn dn_comparison_ignores_case_and_spacing() {
        assert_eq!(
            norm_dn("CN=Bob Smith, OU=People ,DC=Contoso, DC=com"),
            norm_dn("cn=bob smith,ou=people,dc=contoso,dc=com")
        );
        assert_ne!(norm_dn("CN=a\\,b,DC=x"), norm_dn("CN=a,b,DC=x"));
        assert_eq!(norm_dn(""), "");
    }

    #[test]
    fn addresses_follow_proxy_addresses() {
        let e = Entry {
            dn: "CN=x".into(),
            attrs: HashMap::from([
                ("mail".to_owned(), vec!["Old@Contoso.com".to_owned()]),
                (
                    "proxyaddresses".to_owned(),
                    vec![
                        "smtp:old@contoso.com".into(),
                        "SMTP:New@contoso.com".into(),
                        "x500:/o=a".into(),
                        "smtp:bad address@x".into(),
                        "smtp:".into(),
                    ],
                ),
            ]),
            bin: HashMap::new(),
        };
        let (p, a) = addresses(&e);
        assert_eq!(
            (p.as_deref(), a),
            (Some("new@contoso.com"), vec!["old@contoso.com".to_owned()])
        );
        assert_eq!(addresses(&Entry::default()), (None, vec![]));
    }

    #[test]
    fn group_type_and_guid() {
        let g = |t: &str| {
            group_rec(
                &Entry {
                    dn: "CN=g,DC=x".into(),
                    attrs: HashMap::from([("grouptype".to_owned(), vec![t.to_owned()])]),
                    bin: HashMap::new(),
                },
                vec![],
                false,
            )
        };
        assert!(g("-2147483646").security && g("2147483650").security);
        assert!(!g("8").security && !g("2").security && !g("garbage").security);
        assert_eq!(g("8").name, "g");
        let mut e = Entry::default();
        e.bin.insert("objectguid".into(), vec![vec![0xab; 16]]);
        assert_eq!(
            e.guid().as_deref(),
            Some("abababababababababababababababab")
        );
        e.bin.insert("objectguid".into(), vec![vec![1; 3]]);
        assert_eq!(e.guid(), None);
    }

    #[test]
    fn attribute_map_overrides() {
        let cfg = ex_core::Config::from_toml(
            "hostname = \"h\"\n[ldap]\nurls = [\"ldaps://dc\"]\nbind_dn = \"CN=a\"\nbind_password_file = \"/x\"\nbase_dn = \"DC=a\"\n[ldap.sync]\n[ldap.sync.attribute_map]\ndepartment = \"division\"\ncity = \"\"\nbadge = \"employeeID\"\n",
        )
        .unwrap();
        let m = attribute_map(cfg.ldap.as_ref().unwrap().sync.as_ref().unwrap());
        assert_eq!(m["department"], "division");
        assert!(!m.contains_key("city"));
        assert_eq!(m["badge"], "employeeID");
        assert_eq!(m["custom_attribute_15"], "extensionAttribute15");
    }
}
