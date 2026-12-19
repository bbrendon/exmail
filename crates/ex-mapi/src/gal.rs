//! The address book served over NSPI: one Global Address List over all accounts of the server.
//!
//! Every account is a mailbox user with a Minimal Entry ID ([`crate::nspi::mid_for_account`]). The list is sorted by
//! display name. Request bodies follow MS-OXCMAPIHTTP 2.2.5; the directory itself is read-only.

use crate::ids::{MailboxIdentity, address_book_entry_id_typed};
use crate::nspi::{
    MAX_ENTRIES, MID_AMBIGUOUS, MID_BEGINNING_OF_TABLE, MID_CURRENT, MID_END_OF_TABLE, MID_RESOLVED, MID_UNRESOLVED, Stat, finish_cell, mid_for_account, read_aux, user_property, write_empty_aux,
};
use crate::props::{Cell, PropTag, PropValue, Style, ec, encode_string8, pt, read_tag_array32, write_row, write_tag_array32};
use crate::restrict::{PropSource, Restriction};
use crate::wire::{Reader, WireError, WireResult, Writer};
use ex_core::ids as core_ids;
use ex_http::AppState;
use ex_store::AccountKind;
use std::collections::BTreeMap;
use uuid::Uuid;

/// The MId of the organization object (`/o=<organization>`), the object Outlook reads PidTagAddressBookRoomContainers
/// from. Exchange hands out ephemeral MIds counting down from 0xFFFFFFF0 per session; the default address lists take
/// 0xFFFFFFF0..0xFFFFFFEB and the organization 0xFFFFFFEA, as on the lab.
pub const ORG_MID: u32 = 0xFFFF_FFEA;
/// NspiStatus.InvalidBookmark: the STAT names a container that does not exist.
const NSPI_INVALID_BOOKMARK: u32 = 0x8004_0405;
/// PidTagAddressBookProxyAddresses.
const PR_PROXY_ADDRESSES: u16 = 0x800F;
/// PidTagAddressBookRoomContainers.
const PR_ROOM_CONTAINERS: u16 = 0x8C96;
/// `ecError`: what Exchange answers when a string8 property is asked in the Unicode code page.
const NSPI_ERROR: u32 = ec::GENERAL_FAILURE;
const CP_UNICODE: u32 = 1200;
/// EntryId.DisplayType.AbContainer: the display type in the EntryID of an address book container.
const DT_CONTAINER: i32 = 0x100;
/// ContainerFlags.
const CONTAINER_RECIPIENTS: i32 = 0x1;
const CONTAINER_SUBCONTAINERS: i32 = 0x2;
const CONTAINER_UNMODIFIABLE: i32 = 0x8;
const CONTAINER_CONF_ROOMS: i32 = 0x200;

/// A default address list of the hierarchy table (the canned address lists of
/// `CannedAddressListsFilterHelper`, under the "All Address Lists" container).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddressList {
    /// PidTagAddressBookContainerId: the MId a STAT names to browse the list.
    pub mid: u32,
    pub name: &'static str,
    pub depth: i32,
    pub flags: i32,
}

/// The hierarchy as `GetAllAddressListsByHierarchy` orders it: the root container, then its children by display name.
pub const ADDRESS_LISTS: [AddressList; 6] = [
    AddressList { mid: 0xFFFF_FFF0, name: "All Address Lists", depth: 0, flags: CONTAINER_RECIPIENTS | CONTAINER_SUBCONTAINERS | CONTAINER_UNMODIFIABLE },
    AddressList { mid: 0xFFFF_FFEF, name: "All Contacts", depth: 1, flags: CONTAINER_RECIPIENTS | CONTAINER_UNMODIFIABLE },
    AddressList { mid: 0xFFFF_FFEE, name: "All Distribution Lists", depth: 1, flags: CONTAINER_RECIPIENTS | CONTAINER_UNMODIFIABLE },
    AddressList { mid: 0xFFFF_FFED, name: "All Rooms", depth: 1, flags: CONTAINER_RECIPIENTS | CONTAINER_UNMODIFIABLE | CONTAINER_CONF_ROOMS },
    AddressList { mid: 0xFFFF_FFEC, name: "All Users", depth: 1, flags: CONTAINER_RECIPIENTS | CONTAINER_UNMODIFIABLE },
    AddressList { mid: 0xFFFF_FFEB, name: "Public Folders", depth: 1, flags: CONTAINER_RECIPIENTS | CONTAINER_UNMODIFIABLE },
];
const ALL_ROOMS: usize = 3;

impl AddressList {
    /// Does the list hold the entry?
    fn contains(&self, e: &Entry) -> bool {
        match self.name {
            "All Contacts" => matches!(e.kind, EntryKind::Contact),
            "All Distribution Lists" => matches!(e.kind, EntryKind::Group { dynamic: false, .. }),
            "All Rooms" => matches!(e.kind, EntryKind::Mailbox(AccountKind::Room)),
            "All Users" => matches!(e.kind, EntryKind::Mailbox(_)),
            "Public Folders" => matches!(e.kind, EntryKind::PublicFolder),
            // The root container has no recipient filter of its own.
            _ => false,
        }
    }
}

/// `/guid=<hex>`: the legacy DN of an address list.
fn address_list_dn(guid: &Uuid) -> String {
    format!("/guid={}", hex_upper(&guid.to_bytes_le()))
}

/// `/o=NT5/ou=<namespace guid>/cn=<guid>`.
fn nt5_dn(namespace: &Uuid, guid: &Uuid) -> String {
    format!("/o=NT5/ou={}/cn={}", hex_upper(&namespace.to_bytes_le()), hex_upper(&guid.to_bytes_le()))
}

fn hex_upper(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// The legacy DN of the organization object.
fn org_dn() -> String {
    format!("/o={}", core_ids::ORG_NAME)
}
/// Exchange writes every present-flag of an NSPI response as 0xFF (its Writer.WriteBool), never 1.
const HAS: u8 = 0xFF;
/// NspiGetHierarchyInfoFlags.
const HIERARCHY_ONE_OFF: u32 = 2;
const HIERARCHY_UNICODE: u32 = 4;
/// PidTagAddressBookContainerId of the default GAL row.
const GAL_CONTAINER_ID: i32 = 0;
/// The one-off address templates Exchange lists (display name, address type, template GUID) with their shared
/// instance key; these are protocol-visible constants of the default Exchange address templates.
const ONE_OFF_TEMPLATES: [(&str, &str, &str); 5] = [
    ("cc:Mail Address", "CCMAIL", "57E997E4A38C3C4DB2F0F5B2876DD841"),
    ("Microsoft Mail Address", "MS", "6B86F49E3CB2414AABCA12A9912EE549"),
    ("MacMail Address", "MSA", "C71467BB0A347848AECC412CA4ACC8DD"),
    ("Internet Address", "SMTP", "0A2D91691F0C2840A7C99D6A193552CB"),
    ("X.400 Address", "X400", "6573EF59BAFACA459306D3F772E4E4FD"),
];
const ONE_OFF_INSTANCE_KEY: [u8; 4] = [0xEC, 0xFF, 0xFF, 0xFF];
/// `ecError` of NSPI for requests naming something that is not there.
/// NspiStatus.InvalidCodePage / InvalidLocale.
const NSPI_INVALID_CODE_PAGE: u32 = 0x8004_011E;
const NSPI_INVALID_LOCALE: u32 = 0x8004_011F;
const NSPI_NOT_FOUND: u32 = ec::NOT_FOUND;
/// MAPI_E_NO_ACCESS: the directory is read-only.
const NSPI_NO_ACCESS: u32 = ec::ACCESS_DENIED;
/// Most rows one request may return.
const MAX_ROWS: usize = 10_000;
/// PidTagAnr: ambiguous name resolution.
const PR_ANR: u16 = 0x360C;

/// What a directory entry is (the recipient type, which decides PidTagDisplayType and
/// PidTagDisplayTypeEx).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Mailbox(AccountKind),
    Group { room_list: bool, dynamic: bool },
    Contact,
    PublicFolder,
}

pub struct Entry {
    pub mid: u32,
    pub ident: MailboxIdentity,
    pub kind: EntryKind,
    /// Directory attributes (department, office, capacity, ...).
    pub attrs: BTreeMap<String, String>,
    /// Every SMTP address of the object, the primary one first.
    pub addresses: Vec<String>,
    /// The `x500:` proxy addresses (without the prefix): legacyExchangeDNs of the old organisation.
    pub x500: Vec<String>,
}

impl Entry {
    pub fn plain(mid: u32, ident: MailboxIdentity) -> Entry {
        let addresses = vec![ident.address.clone()];
        Entry { mid, ident, kind: EntryKind::Mailbox(AccountKind::User), attrs: BTreeMap::new(), addresses, x500: Vec::new() }
    }

    /// `(PidTagDisplayType, PidTagDisplayTypeEx, PidTagObjectType)`.
    fn types(&self) -> (i32, i32, i32) {
        use crate::dir::{dt, dtex};
        match self.kind {
            EntryKind::Mailbox(k) => {
                let (a, b) = crate::dir::mailbox_display_types(k);
                (a, b, 6)
            }
            EntryKind::Group { room_list: true, .. } => (dt::DISTLIST, dtex::ROOM_LIST, 8),
            EntryKind::Group { dynamic: true, .. } => (dt::AGENT, dtex::DYNAMIC_DISTRIBUTION_GROUP, 8),
            EntryKind::Group { .. } => (dt::DISTLIST, dtex::SECURITY_DISTRIBUTION_GROUP, 8),
            EntryKind::Contact => (dt::REMOTE_MAILUSER, dtex::REMOTE_MAIL_USER, 6),
            EntryKind::PublicFolder => (dt::FORUM, dtex::PUBLIC_FOLDER, 6),
        }
    }
}

/// MS-OXPROPS: address book properties of a directory attribute.
const ATTR_PROPS: [(&str, u16, bool); 10] = [
    ("department", 0x3A18, false),
    ("office", 0x3A19, false),
    ("company", 0x3A16, false),
    ("title", 0x3A17, false),
    ("phone", 0x3A08, false),
    ("mobile", 0x3A1C, false),
    ("city", 0x3A27, false),
    ("country", 0x3A26, false),
    ("capacity", 0x0807, true),
    ("location", 0x0809, false),
];

/// A property of a directory entry: the entry's own types and attributes first, then the mailbox identity ones.
pub fn entry_cell(e: &Entry, cpid: u32, tag: PropTag) -> Cell {
    let (dtype, dex, otype) = e.types();
    let v = match tag.id() {
        0x3900 => Some(PropValue::I32(dtype)),
        0x3905 => Some(PropValue::I32(dex)),
        0x0FFE => Some(PropValue::I32(otype)),
        0x0FFF | 0x6619 | 0x0FF9 | 0x3902 => Some(PropValue::Binary(crate::ids::address_book_entry_id_typed(&e.ident.legacy_dn, dtype))),
        PR_PROXY_ADDRESSES => proxy_addresses(&e.addresses).map(|mut v| {
            v.extend(e.x500.iter().map(|x| format!("x500:{x}")));
            PropValue::MvUnicode(v)
        }),
        id => ATTR_PROPS.iter().find(|(_, p, _)| *p == id).and_then(|(name, _, numeric)| {
            let v = e.attrs.get(*name)?;
            if *numeric { v.trim().parse::<i32>().ok().map(PropValue::I32) } else { Some(PropValue::Unicode(v.clone())) }
        }),
    };
    match v {
        Some(v) => finish_cell(v, tag, cpid),
        None => user_property(&e.ident, e.mid, cpid, tag),
    }
}

/// PidTagAddressBookProxyAddresses: the primary address as `SMTP:`, the others as `smtp:`; not found without addresses.
fn proxy_addresses(addresses: &[String]) -> Option<Vec<String>> {
    if addresses.is_empty() {
        return None;
    }
    Some(addresses.iter().enumerate().map(|(i, a)| format!("{}:{a}", if i == 0 { "SMTP" } else { "smtp" })).collect())
}

/// Namespace of the GUIDs of the address lists of a deployment.
fn address_list_namespace(hostname: &str) -> Uuid {
    Uuid::new_v5(&core_ids::deployment_id(hostname), b"address-lists")
}

/// The MId of a group, contact or public folder: a stable range per kind (accounts use [`mid_for_account`]).
pub fn mid_for_group(id: i64) -> u32 {
    0x4000_0000 | (u32::try_from(id).unwrap_or(0) & 0x0FFF_FFFF)
}

pub struct Gal {
    entries: Vec<Entry>,
    cpid: u32,
    /// Namespace of the GUIDs of this deployment's address lists.
    ns: Uuid,
    /// The display templates (`[address_book] template_dir`), when configured.
    templates: Option<std::sync::Arc<crate::templates::Templates>>,
}

/// Which NSPI request a body belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    GetProps,
    QueryRows,
    ResolveNames,
    GetSpecialTable,
    UpdateStat,
    SeekEntries,
    GetMatches,
    GetPropList,
    DnToMinId,
    CompareMinIds,
    GetTemplateInfo,
    ModLinkAtt,
    ModProps,
    QueryColumns,
    ResortRestriction,
}

impl Op {
    pub fn parse(s: &str) -> Option<Op> {
        const ALL: [(&str, Op); 17] = [
            ("GetProps", Op::GetProps),
            ("QueryRows", Op::QueryRows),
            ("ResolveNames", Op::ResolveNames),
            ("GetSpecialTable", Op::GetSpecialTable),
            ("UpdateStat", Op::UpdateStat),
            ("SeekEntries", Op::SeekEntries),
            ("GetMatches", Op::GetMatches),
            ("GetPropList", Op::GetPropList),
            ("DNToMId", Op::DnToMinId),
            ("DnToMinId", Op::DnToMinId),
            ("CompareMIds", Op::CompareMinIds),
            ("CompareMinIds", Op::CompareMinIds),
            ("GetTemplateInfo", Op::GetTemplateInfo),
            ("ModLinkAtt", Op::ModLinkAtt),
            ("ModProps", Op::ModProps),
            ("QueryColumns", Op::QueryColumns),
            ("ResortRestriction", Op::ResortRestriction),
        ];
        ALL.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)).map(|(_, o)| *o)
    }
}

/// The version of the hierarchy table: a non-zero hash of its rows.
fn hierarchy_version(rows: &[u8]) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in rows {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    (h & 0x7FFF_FFFF).max(1)
}

/// FNV-1a of the lower-cased text: a stable number per address.
fn stable_hash(s: &str) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in s.to_ascii_lowercase().bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn ok_body(code: u32) -> Writer {
    let mut w = Writer::new();
    w.u32(0).u32(code);
    w
}

fn read_opt_stat(r: &mut Reader<'_>) -> WireResult<Option<Stat>> {
    if r.u8()? != 0 { Ok(Some(Stat::read(r)?)) } else { Ok(None) }
}

fn write_opt_stat(w: &mut Writer, s: Option<&Stat>) {
    match s {
        Some(s) => {
            w.u8(HAS);
            s.write(w);
        }
        None => {
            w.u8(0);
        }
    }
}

fn read_mids(r: &mut Reader<'_>) -> WireResult<Vec<u32>> {
    let n = r.u32()? as usize;
    if n > MAX_ENTRIES {
        return Err(WireError::Invalid("too many entries"));
    }
    r.check_count(n, 4)?;
    (0..n).map(|_| r.u32()).collect()
}

fn read_opt_tags(r: &mut Reader<'_>) -> WireResult<Option<Vec<PropTag>>> {
    if r.u8()? != 0 { Ok(Some(read_tag_array32(r)?)) } else { Ok(None) }
}

/// Columns of a request that names none.
fn columns(requested: Option<Vec<PropTag>>) -> Vec<PropTag> {
    requested.filter(|c| !c.is_empty()).unwrap_or_else(crate::nspi::default_tags)
}

/// The case-folded keys a name is compared against.
fn keys(e: &Entry) -> Vec<String> {
    let alias = e.ident.address.split('@').next().unwrap_or_default();
    [e.ident.display_name.as_str(), e.ident.address.as_str(), alias, e.ident.legacy_dn.as_str()].iter().map(|s| s.to_lowercase()).collect()
}

/// The needle of an ANR string, lower case, and whether only an exact match counts: in AD's ambiguous name
/// resolution a leading "=" asks for an exact match (Outlook resolves a typed address as "=SMTP:user@domain").
fn anr_needle(text: &str) -> Option<(bool, String)> {
    let t = text.trim();
    let (exact_only, t) = match t.strip_prefix('=') {
        Some(rest) => (true, rest),
        None => (false, t),
    };
    let n = strip_smtp(t).to_lowercase();
    (!n.is_empty()).then_some((exact_only, n))
}

/// An exact ANR match: a key of the entry or any of its proxy addresses (proxyAddresses is an ANR attribute).
fn anr_exact(e: &Entry, needle: &str) -> bool {
    keys(e).iter().any(|k| k == needle) || e.addresses.iter().chain(e.x500.iter()).any(|a| a.eq_ignore_ascii_case(needle))
}

fn strip_smtp(n: &str) -> &str {
    let t = n.trim();
    match t.get(..5) {
        Some(p) if p.eq_ignore_ascii_case("smtp:") => &t[5..],
        _ => t,
    }
}

/// Entries an ambiguous name could mean: prefix of the display name, a word of it, the alias or the address.
fn prefix_matches(e: &Entry, needle: &str) -> bool {
    let n = needle.to_lowercase();
    if n.is_empty() {
        return false;
    }
    let ks = keys(e);
    ks.iter().any(|k| k.starts_with(&n)) || e.ident.display_name.to_lowercase().split_whitespace().any(|w| w.starts_with(&n))
}

/// A directory entry as a restriction source.
struct EntrySource<'a> {
    e: &'a Entry,
    cpid: u32,
}

impl PropSource for EntrySource<'_> {
    fn get(&self, tag: PropTag) -> Option<PropValue> {
        match entry_cell(self.e, self.cpid, tag) {
            Cell::Value(v) => Some(v),
            _ => None,
        }
    }
}

/// Evaluates an address book filter: PidTagAnr matches the way name resolution does, the rest is ordinary.
fn filter_matches(r: &Restriction, e: &Entry, cpid: u32) -> bool {
    match r {
        Restriction::And(v) => v.iter().all(|c| filter_matches(c, e, cpid)),
        Restriction::Or(v) => v.iter().any(|c| filter_matches(c, e, cpid)),
        Restriction::Not(c) => !filter_matches(c, e, cpid),
        Restriction::Property { tag, value, .. } | Restriction::Content { tag, value, .. } if tag.id() == PR_ANR => {
            let text = match value {
                PropValue::Unicode(s) => s.clone(),
                PropValue::Str8(b) => String::from_utf8_lossy(b).into_owned(),
                _ => return false,
            };
            let Some((exact_only, n)) = anr_needle(&text) else {
                return false;
            };
            anr_exact(e, &n) || (!exact_only && prefix_matches(e, &n))
        }
        other => other.matches(&EntrySource { e, cpid }),
    }
}

impl Gal {
    /// Reads the address list from the directory: mailboxes of every kind, groups, contacts and mail-enabled public
    /// folders that are not hidden.
    pub async fn load(state: &AppState, cpid: u32) -> Gal {
        let host = &state.config.hostname;
        let mut entries: Vec<Entry> = Vec::new();
        match crate::dir::snapshot(state).await {
            Some(snap) => {
                for a in snap.accounts().filter(|a| !a.hidden && a.kind != AccountKind::Public) {
                    entries.push(Entry {
                        mid: mid_for_account(a.id),
                        ident: MailboxIdentity::new(a.id, &a.address, &a.display_name, host),
                        kind: EntryKind::Mailbox(a.kind),
                        attrs: a.attrs.clone(),
                        addresses: std::iter::once(a.address.clone()).chain(a.aliases.iter().cloned()).collect(),
                        x500: snap.account_x500(a.id),
                    });
                }
                for g in snap.groups().filter(|g| !g.hidden) {
                    let Some(addr) = &g.address else { continue };
                    entries.push(Entry {
                        mid: mid_for_group(g.id),
                        ident: MailboxIdentity::new(g.id, addr, &g.display_name, host),
                        kind: EntryKind::Group { room_list: g.room_list, dynamic: g.is_dynamic() },
                        attrs: BTreeMap::new(),
                        addresses: std::iter::once(addr.clone()).chain(snap.group_aliases(g.id).iter().cloned()).collect(),
                        x500: snap.group_x500(g.id),
                    });
                }
                // Contacts and public folders have no row id in the snapshot's address list: their MIds come from
                // a stable hash of the address, probing past a collision.
                let mut used: std::collections::HashSet<u32> = entries.iter().map(|e| e.mid).collect();
                for g in snap.gal() {
                    let kind = match g.kind {
                        ex_directory::GalKind::Contact => EntryKind::Contact,
                        ex_directory::GalKind::PublicFolder => EntryKind::PublicFolder,
                        _ => continue,
                    };
                    let mut mid = 0x6000_0000 | (stable_hash(&g.address) & 0x0FFF_FFFF);
                    while !used.insert(mid) {
                        mid += 1;
                    }
                    entries.push(Entry { mid, ident: MailboxIdentity::new(0, &g.address, &g.display_name, host), kind, attrs: BTreeMap::new(), addresses: vec![g.address.clone()], x500: Vec::new() });
                }
            }
            None => {
                let accounts = state.store.accounts().await.unwrap_or_default();
                entries.extend(accounts.iter().map(|a| Entry::plain(mid_for_account(a.id), MailboxIdentity::new(a.id, &a.primary_address, &a.display_name, host))));
            }
        }
        entries.sort_by(|a, b| a.ident.display_name.to_lowercase().cmp(&b.ident.display_name.to_lowercase()).then_with(|| a.ident.address.cmp(&b.ident.address)));
        Gal { entries, cpid, ns: address_list_namespace(host), templates: state.config.address_book.template_dir.as_deref().and_then(crate::templates::load) }
    }

    /// Every entry of the address list, sorted by display name (the offline address book is built from it).
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The entry for an SMTP address (tests).
    #[cfg(test)]
    pub(crate) fn find(&self, address: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.ident.address.eq_ignore_ascii_case(address))
    }

    fn pos_of(&self, mid: u32) -> Option<usize> {
        self.entries.iter().position(|e| e.mid == mid)
    }

    fn entry(&self, mid: u32) -> Option<&Entry> {
        self.entries.iter().find(|e| e.mid == mid)
    }

    /// The code page a request names in its STAT, which the answer repeats (the default when it names none).
    fn cp_of(&self, st: Option<&Stat>) -> u32 {
        st.map(|s| s.code_page).filter(|c| *c != 0).unwrap_or(self.cpid)
    }

    /// The entries of the container a STAT names, as positions in `entries`: the GAL for container 0, a default
    /// address list for its MId, `None` for any other id.
    fn scope(&self, container: u32) -> Option<Vec<usize>> {
        if container == 0 {
            return Some((0..self.entries.len()).collect());
        }
        let list = ADDRESS_LISTS.iter().find(|l| l.mid == container)?;
        Some(self.entries.iter().enumerate().filter(|(_, e)| list.contains(e)).map(|(i, _)| i).collect())
    }

    /// Position of the STAT's current record in `list`.
    fn stat_pos(&self, list: &[usize], st: &Stat) -> usize {
        match st.current_rec {
            MID_BEGINNING_OF_TABLE | MID_CURRENT => 0,
            MID_END_OF_TABLE => list.len(),
            m => list.iter().position(|i| self.entries[*i].mid == m).unwrap_or(0),
        }
    }

    fn state_at(&self, list: &[usize], mut st: Stat, pos: usize) -> Stat {
        st.current_rec = list.get(pos).map_or(MID_END_OF_TABLE, |i| self.entries[*i].mid);
        st.delta = 0;
        st.num_pos = pos.min(u32::MAX as usize) as u32;
        st.total_recs = list.len().min(u32::MAX as usize) as u32;
        st.code_page = if st.code_page == 0 { self.cpid } else { st.code_page };
        st
    }

    /// The answer of a request that names a container that does not exist.
    fn invalid_bookmark(&self, with_stat: bool) -> Vec<u8> {
        let mut w = ok_body(NSPI_INVALID_BOOKMARK);
        w.u8(0);
        if with_stat {
            w.u8(0);
        }
        write_empty_aux(&mut w);
        w.into_vec()
    }

    /// A property of the object a MId names: a directory entry or the organization.
    fn cell(&self, mid: u32, tag: PropTag, cp: u32) -> Option<Cell> {
        if mid == ORG_MID {
            return Some(self.org_cell(tag, cp));
        }
        self.entry(mid).map(|e| entry_cell(e, cp, tag))
    }

    /// A property of the organization object (`/o=<organization>`).
    // The organization is an organizationalUnit object that NspiPropMapper reads like any recipient;
    // on the lab only these properties have a value (PidTagDisplayName is not found).
    fn org_cell(&self, tag: PropTag, cp: u32) -> Cell {
        let v = match tag.id() {
            0x3003 => PropValue::Unicode(org_dn()),
            0x0FFF | 0x6619 => PropValue::Binary(crate::ids::address_book_entry_id_typed(&org_dn(), 3)),
            0x3900 => PropValue::I32(3),
            0x0FFE => PropValue::I32(6),
            PR_ROOM_CONTAINERS => PropValue::MvUnicode(self.room_containers()),
            _ => return Cell::not_found(),
        };
        finish_cell(v, tag, cp)
    }

    /// PidTagAddressBookRoomContainers: the legacy DN of the All Rooms address list.
    fn room_containers(&self) -> Vec<String> {
        vec![nt5_dn(&Uuid::new_v5(&self.ns, b"configuration"), &self.list_guid(&ADDRESS_LISTS[ALL_ROOMS]))]
    }

    /// The GUID of a default address list of this deployment.
    fn list_guid(&self, l: &AddressList) -> Uuid {
        Uuid::new_v5(&self.ns, l.name.as_bytes())
    }

    /// The EntryID of a default address list.
    fn list_entry_id(&self, l: &AddressList) -> Vec<u8> {
        address_book_entry_id_typed(&address_list_dn(&self.list_guid(l)), DT_CONTAINER)
    }

    /// The column list of a row set: a column is announced with the tag of its
    /// first value that is not an error, and with an error tag (PtypErrorCode) when every row lacks it; no rows, no
    /// columns.
    fn response_columns(&self, mids: &[u32], cols: &[PropTag], cp: u32) -> Vec<PropTag> {
        if mids.is_empty() {
            return Vec::new();
        }
        cols.iter()
            .map(|c| {
                let has_value = mids.iter().any(|m| (*m == ORG_MID || self.entry(*m).is_some()) && matches!(self.cell(*m, *c, cp), Some(Cell::Value(_))));
                if has_value { *c } else { PropTag::new(c.id(), pt::ERROR) }
            })
            .collect()
    }

    fn row(&self, w: &mut Writer, mid: u32, cols: &[PropTag], cp: u32) {
        let cells: Vec<Cell> = match (mid == ORG_MID).then_some(()).or_else(|| self.entry(mid).map(|_| ())) {
            Some(()) => cols.iter().filter_map(|t| self.cell(mid, *t, cp)).collect(),
            None => vec![Cell::not_found(); cols.len()],
        };
        write_row(w, cols, &cells, Style::Nspi);
    }

    /// The default Global Address List row of the hierarchy table.
    // The first row is the default GAL (container id 0, no display name).
    fn container_row(&self, w: &mut Writer, unicode: bool) {
        w.u32(6);
        PropValue::Binary(address_book_entry_id_typed("/", DT_CONTAINER)).write_tagged(w, 0x0FFF, Style::Nspi);
        PropValue::I32(CONTAINER_RECIPIENTS | CONTAINER_UNMODIFIABLE).write_tagged(w, 0x3600, Style::Nspi);
        PropValue::I32(0).write_tagged(w, 0x3005, Style::Nspi);
        PropValue::I32(GAL_CONTAINER_ID).write_tagged(w, 0xFFFD, Style::Nspi);
        // The display name is null: tag, then a not-present flag.
        w.u32(PropTag::new(0x3001, if unicode { pt::UNICODE } else { pt::STRING8 }).0).u8(0);
        PropValue::Bool(false).write_tagged(w, 0xFFFB, Style::Nspi);
    }

    /// The row of a default address list of the hierarchy table.
    // Entry id, container flags, depth, container id, display name, "is
    // master" and, for a list below another, the entry id of its parent.
    fn list_row(&self, w: &mut Writer, l: &AddressList, unicode: bool, cp: u32) {
        let parent = (l.depth > 0).then(|| &ADDRESS_LISTS[0]);
        w.u32(if parent.is_some() { 7 } else { 6 });
        PropValue::Binary(self.list_entry_id(l)).write_tagged(w, 0x0FFF, Style::Nspi);
        PropValue::I32(l.flags).write_tagged(w, 0x3600, Style::Nspi);
        PropValue::I32(l.depth).write_tagged(w, 0x3005, Style::Nspi);
        PropValue::I32(l.mid as i32).write_tagged(w, 0xFFFD, Style::Nspi);
        let name = if unicode { PropValue::Unicode(l.name.into()) } else { PropValue::Str8(encode_string8(l.name, cp)) };
        name.write_tagged(w, 0x3001, Style::Nspi);
        PropValue::Bool(false).write_tagged(w, 0xFFFB, Style::Nspi);
        if let Some(p) = parent {
            PropValue::Binary(self.list_entry_id(p)).write_tagged(w, 0xFFFC, Style::Nspi);
        }
    }

    /// Resolves a name: exact keys first, then prefixes. Returns the entries it could mean.
    fn resolve(&self, name: &str) -> Vec<&Entry> {
        let t = name.trim();
        let t = t.strip_prefix("EX:").or_else(|| t.strip_prefix("ex:")).filter(|r| r.starts_with('/')).unwrap_or(t);
        let Some((exact_only, n)) = anr_needle(t) else {
            return Vec::new();
        };
        let exact: Vec<&Entry> = self.entries.iter().filter(|e| anr_exact(e, &n)).collect();
        if !exact.is_empty() || exact_only {
            return exact;
        }
        self.entries.iter().filter(|e| prefix_matches(e, &n)).collect()
    }

    /// Handles one NSPI request body. `own` is the logged-in user's directory entry.
    pub fn handle(&self, op: Op, body: &[u8]) -> WireResult<Vec<u8>> {
        match op {
            Op::GetProps => self.get_props(body),
            Op::QueryRows => self.query_rows(body),
            Op::ResolveNames => self.resolve_names(body),
            Op::GetSpecialTable => self.get_special_table(body),
            Op::UpdateStat => self.update_stat(body),
            Op::SeekEntries => self.seek_entries(body),
            Op::GetMatches => self.get_matches(body),
            Op::GetPropList => self.get_prop_list(body),
            Op::DnToMinId => self.dn_to_mid(body),
            Op::CompareMinIds => self.compare_mids(body),
            Op::QueryColumns => {
                let mut r = Reader::new(body);
                r.skip(8)?;
                read_aux(&mut r)?;
                let mut w = ok_body(ec::SUCCESS);
                w.u8(HAS);
                write_tag_array32(&mut w, &crate::nspi::default_tags());
                write_empty_aux(&mut w);
                Ok(w.into_vec())
            }
            Op::ResortRestriction => {
                let mut r = Reader::new(body);
                r.skip(4)?;
                let st = read_opt_stat(&mut r)?;
                let ids = if r.u8()? != 0 { read_mids(&mut r)? } else { Vec::new() };
                read_aux(&mut r)?;
                let mut kept: Vec<u32> = ids.into_iter().filter(|m| self.entry(*m).is_some()).collect();
                kept.sort_by_key(|m| self.pos_of(*m).unwrap_or(usize::MAX));
                let mut w = ok_body(ec::SUCCESS);
                write_opt_stat(&mut w, st.as_ref());
                w.u8(HAS).u32(kept.len() as u32);
                for m in kept {
                    w.u32(m);
                }
                write_empty_aux(&mut w);
                Ok(w.into_vec())
            }
            Op::GetTemplateInfo => self.get_template_info(body),
            Op::ModLinkAtt | Op::ModProps => {
                let mut w = ok_body(NSPI_NO_ACCESS);
                write_empty_aux(&mut w);
                Ok(w.into_vec())
            }
        }
    }

    /// NspiGetTemplateInfo: the display template (the Properties dialog of an entry) of a display type and locale, or of
    /// a template DN.
    fn get_template_info(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let flags = r.u32()?;
        let display_type = r.u32()?;
        let dn = if r.u8()? != 0 { Some(String::from_utf8_lossy(r.cstr()?).into_owned()) } else { None };
        let cp = r.u32()?;
        let locale = r.u32()?;
        read_aux(&mut r)?;
        let fail = |code: u32| {
            let mut w = ok_body(code);
            w.u32(0).u8(0);
            write_empty_aux(&mut w);
            Ok(w.into_vec())
        };
        // The Unicode code page cannot carry the string8 parts.
        if cp == CP_UNICODE {
            return fail(NSPI_INVALID_CODE_PAGE);
        }
        let found = self.templates.as_ref().and_then(|t| match dn.as_deref().filter(|d| !d.is_empty()) {
            Some(dn) => t.find_dn(dn),
            None => t.find_display(locale, display_type),
        });
        let Some(t) = found else { return fail(NSPI_INVALID_LOCALE) };
        let row = crate::templates::template_row(t, flags, cp);
        let mut w = ok_body(ec::SUCCESS);
        w.u32(cp).u8(HAS).u32(row.len() as u32);
        for (tag, v) in &row {
            v.write_tagged(&mut w, tag.id(), Style::Nspi);
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn get_props(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let _flags = r.u32()?;
        let state = read_opt_stat(&mut r)?;
        let want = columns(read_opt_tags(&mut r)?);
        read_aux(&mut r)?;
        let mid = state.map_or(MID_BEGINNING_OF_TABLE, |s| s.current_rec);
        let cp = self.cp_of(state.as_ref());
        let mut w;
        match want.iter().map(|t| self.cell(mid, *t, cp)).collect::<Option<Vec<Cell>>>() {
            None => {
                w = ok_body(NSPI_NOT_FOUND);
                w.u32(cp).u8(0);
            }
            // String8 values cannot be encoded in the Unicode code page; the whole request fails.
            Some(cells) if cp == CP_UNICODE && cells.iter().any(|c| matches!(c, Cell::Value(PropValue::Str8(_) | PropValue::MvStr8(_)))) => {
                w = ok_body(NSPI_ERROR);
                w.u32(cp).u8(0);
            }
            Some(cells) => {
                let any_error = cells.iter().any(|c| !matches!(c, Cell::Value(_)));
                w = ok_body(if any_error { ec::ERRORS_RETURNED } else { ec::SUCCESS });
                w.u32(cp).u8(HAS).u32(want.len() as u32);
                for (tag, cell) in want.iter().zip(&cells) {
                    match cell {
                        Cell::Value(v) => v.write_tagged(&mut w, tag.id(), Style::Nspi),
                        Cell::NoValue | Cell::Error(_) => {
                            let code = if let Cell::Error(c) = cell { *c } else { ec::NOT_FOUND };
                            PropValue::Error(code).write_tagged(&mut w, tag.id(), Style::Nspi);
                        }
                    }
                }
            }
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn get_prop_list(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let _flags = r.u32()?;
        let mid = r.u32()?;
        // The code page may or may not follow, depending on the client; the auxiliary buffer ends the body.
        let mut probe = r.clone();
        if read_aux(&mut probe).is_err() || !probe.is_empty() {
            r.u32()?;
        }
        read_aux(&mut r)?;
        let mut w;
        if self.entry(mid).is_none() {
            w = ok_body(NSPI_NOT_FOUND);
            w.u8(0);
        } else {
            let tags: Vec<PropTag> = [0x3001u16, 0x0FFF, 0x3002, 0x3003, 0x39FE, 0x0FFE, 0x3900, 0x3905, 0x3A00, 0x300B, 0x0FF6, 0x3A20, 0x6619, 0x800F]
                .iter()
                .filter_map(|id| {
                    let probe = self.entries.first()?;
                    match entry_cell(probe, self.cpid, PropTag::new(*id, pt::UNSPECIFIED)) {
                        Cell::Value(v) => Some(PropTag::new(*id, v.ptype())),
                        _ => None,
                    }
                })
                .collect();
            w = ok_body(ec::SUCCESS);
            w.u8(HAS);
            write_tag_array32(&mut w, &tags);
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn query_rows(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let _flags = r.u32()?;
        let state = read_opt_stat(&mut r)?;
        let explicit = read_mids(&mut r)?;
        let count = (r.u32()? as usize).min(MAX_ROWS);
        let cols = columns(read_opt_tags(&mut r)?);
        read_aux(&mut r)?;

        let cp = self.cp_of(state.as_ref());
        let (mids, new_state): (Vec<u32>, Option<Stat>) = if !explicit.is_empty() {
            (explicit.into_iter().take(count).collect(), state)
        } else {
            let st = state.unwrap_or_default();
            let Some(list) = self.scope(st.container_id) else {
                return Ok(self.invalid_bookmark(true));
            };
            let pos = (self.stat_pos(&list, &st) as i64 + i64::from(st.delta)).clamp(0, list.len() as i64) as usize;
            let end = (pos + count).min(list.len());
            let mids: Vec<u32> = list[pos..end].iter().map(|i| self.entries[*i].mid).collect();
            (mids, Some(self.state_at(&list, st, end)))
        };
        let mut w = ok_body(ec::SUCCESS);
        write_opt_stat(&mut w, new_state.as_ref());
        w.u8(HAS);
        // The columns of the rowset, empty when it has no rows.
        write_tag_array32(&mut w, &self.response_columns(&mids, &cols, cp));
        w.u32(mids.len() as u32);
        for m in mids {
            self.row(&mut w, m, &cols, cp);
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn resolve_names(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let _reserved = r.u32()?;
        let state = read_opt_stat(&mut r)?;
        let cp = self.cp_of(state.as_ref());
        let cols = columns(read_opt_tags(&mut r)?);
        let mut names = Vec::new();
        if r.u8()? != 0 {
            let n = r.u32()? as usize;
            if n > MAX_ENTRIES {
                return Err(WireError::Invalid("too many names"));
            }
            // Each name is at least its 2-byte terminator.
            r.check_count(n, 2)?;
            for _ in 0..n {
                names.push(r.utf16z()?);
            }
        }
        read_aux(&mut r)?;

        let mut results = Vec::with_capacity(names.len());
        let mut resolved: Vec<u32> = Vec::new();
        for n in &names {
            let found = self.resolve(n);
            match found.as_slice() {
                [] => results.push(MID_UNRESOLVED),
                [one] => {
                    results.push(MID_RESOLVED);
                    resolved.push(one.mid);
                }
                _ => results.push(MID_AMBIGUOUS),
            }
        }
        let mut w = ok_body(ec::SUCCESS);
        w.u32(cp);
        if names.is_empty() {
            w.u8(0);
        } else {
            w.u8(HAS).u32(results.len() as u32);
            for m in &results {
                w.u32(*m);
            }
        }
        if resolved.is_empty() {
            w.u8(HAS);
            write_tag_array32(&mut w, &[]);
            w.u32(0);
        } else {
            w.u8(HAS);
            write_tag_array32(&mut w, &self.response_columns(&resolved, &cols, cp));
            w.u32(resolved.len() as u32);
            for m in resolved {
                self.row(&mut w, m, &cols, cp);
            }
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn get_special_table(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let flags = r.u32()?;
        let state = read_opt_stat(&mut r)?;
        // The request's version is only echoed back for the one-off table; the rows are always sent.
        let version = if r.u8()? != 0 { r.u32()? } else { 0 };
        read_aux(&mut r)?;
        let cp = self.cp_of(state.as_ref());
        let mut w = ok_body(ec::SUCCESS);
        w.u32(cp);
        if flags & HIERARCHY_ONE_OFF != 0 {
            let unicode = cp == CP_UNICODE;
            w.u8(HAS).u32(version).u8(HAS).u32(ONE_OFF_TEMPLATES.len() as u32);
            for (name, addr_type, guid) in ONE_OFF_TEMPLATES {
                w.u32(7);
                let text = |s: &str| if unicode { PropValue::Unicode(s.into()) } else { PropValue::Str8(encode_string8(s, self.cpid)) };
                text(name).write_tagged(&mut w, 0x3001, Style::Nspi);
                text(addr_type).write_tagged(&mut w, 0x3002, Style::Nspi);
                PropValue::I32(0).write_tagged(&mut w, 0x3900, Style::Nspi);
                PropValue::I32(0).write_tagged(&mut w, 0x3005, Style::Nspi);
                PropValue::Bool(true).write_tagged(&mut w, 0x3609, Style::Nspi);
                PropValue::Binary(ONE_OFF_INSTANCE_KEY.to_vec()).write_tagged(&mut w, 0x0FF6, Style::Nspi);
                let dn = format!("/o=NT5/ou=00000000000000000000000000000000/cn={guid}");
                PropValue::Binary(address_book_entry_id_typed(&dn, 0x102)).write_tagged(&mut w, 0x0FFF, Style::Nspi);
            }
        } else {
            let unicode = flags & HIERARCHY_UNICODE != 0;
            let mut rows = Writer::new();
            self.container_row(&mut rows, unicode);
            for l in &ADDRESS_LISTS {
                self.list_row(&mut rows, l, unicode, cp);
            }
            // The version is `rowset.GetHashCode()`, an arbitrary number that is not meant to be
            // interpreted; a hash of the rows tells a client the table changed when it does.
            w.u8(HAS).u32(hierarchy_version(rows.as_slice())).u8(HAS).u32(1 + ADDRESS_LISTS.len() as u32);
            w.bytes(rows.as_slice());
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn update_stat(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let _reserved = r.u32()?;
        let state = read_opt_stat(&mut r)?;
        let want_delta = r.u8()? != 0;
        read_aux(&mut r)?;
        let Some(st) = state else {
            let mut w = ok_body(ec::INVALID_PARAMETER);
            w.u8(0).u8(0);
            write_empty_aux(&mut w);
            return Ok(w.into_vec());
        };
        let Some(list) = self.scope(st.container_id) else {
            return Ok(self.invalid_bookmark(false));
        };
        let before = self.stat_pos(&list, &st);
        let after = (before as i64 + i64::from(st.delta)).clamp(0, list.len() as i64) as usize;
        let new = self.state_at(&list, st, after);
        let mut w = ok_body(ec::SUCCESS);
        write_opt_stat(&mut w, Some(&new));
        if want_delta {
            w.u8(HAS).i32((after as i64 - before as i64) as i32);
        } else {
            w.u8(0);
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn seek_entries(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let _reserved = r.u32()?;
        let state = read_opt_stat(&mut r)?;
        let target = if r.u8()? != 0 { Some(PropValue::read_tagged(&mut r, Style::Nspi)?) } else { None };
        let explicit = if r.u8()? != 0 { read_mids(&mut r)? } else { Vec::new() };
        let cols = columns(read_opt_tags(&mut r)?);
        read_aux(&mut r)?;
        let st = state.unwrap_or_default();
        let Some((tag, value)) = target else {
            let mut w = ok_body(ec::INVALID_PARAMETER);
            w.u8(0).u8(0);
            write_empty_aux(&mut w);
            return Ok(w.into_vec());
        };
        let wanted = match &value {
            PropValue::Unicode(s) => s.to_lowercase(),
            PropValue::Str8(b) => String::from_utf8_lossy(b).to_lowercase(),
            _ => String::new(),
        };
        let Some(scope) = self.scope(st.container_id) else {
            return Ok(self.invalid_bookmark(true));
        };
        let pool: Vec<usize> = if explicit.is_empty() { scope.clone() } else { explicit.iter().filter_map(|m| self.pos_of(*m)).collect() };
        // The first entry at or after the target in display name order.
        let hit = pool.into_iter().find(|p| {
            let e = &self.entries[*p];
            let name = match entry_cell(e, self.cpid, tag.with_type(pt::UNICODE)) {
                Cell::Value(PropValue::Unicode(s)) => s.to_lowercase(),
                _ => e.ident.display_name.to_lowercase(),
            };
            name >= wanted
        });
        let mut w;
        match hit {
            Some(pos) => {
                let at = scope.iter().position(|i| *i == pos).unwrap_or(0);
                let new = self.state_at(&scope, st, at);
                w = ok_body(ec::SUCCESS);
                write_opt_stat(&mut w, Some(&new));
                w.u8(HAS);
                let (mid, cp) = (self.entries[pos].mid, self.cp_of(Some(&st)));
                write_tag_array32(&mut w, &self.response_columns(&[mid], &cols, cp));
                w.u32(1);
                self.row(&mut w, mid, &cols, cp);
            }
            None => {
                w = ok_body(NSPI_NOT_FOUND);
                write_opt_stat(&mut w, Some(&st));
                w.u8(0);
            }
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn get_matches(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let _reserved = r.u32()?;
        let state = read_opt_stat(&mut r)?;
        let explicit = if r.u8()? != 0 { Some(read_mids(&mut r)?) } else { None };
        let _interface_flags = r.u32()?;
        let filter = if r.u8()? != 0 { Some(Restriction::read_nspi(&mut r)?) } else { None };
        if r.u8()? != 0 {
            r.skip(16 + 4)?;
        }
        let count = (r.u32()? as usize).min(MAX_ROWS);
        let cols = read_opt_tags(&mut r)?;
        read_aux(&mut r)?;

        let cp = self.cp_of(state.as_ref());
        // A container that is neither the GAL nor an address list holds nothing (the lab answers an empty
        // success to Outlook's GetMatches on its hierarchy ids).
        let scope = match &state {
            Some(s) if s.container_id != 0 => self.scope(s.container_id).unwrap_or_default(),
            _ => (0..self.entries.len()).collect(),
        };
        let pool: Vec<&Entry> = match &explicit {
            Some(ids) => ids.iter().filter_map(|m| self.entry(*m)).collect(),
            None => scope.iter().map(|i| &self.entries[*i]).collect(),
        };
        let matched: Vec<&Entry> = pool.into_iter().filter(|e| filter.as_ref().is_none_or(|f| filter_matches(f, e, cp))).take(MAX_ENTRIES).collect();
        let mut w = ok_body(ec::SUCCESS);
        // The lab echoes it unchanged (lab7.mitm #533).
        write_opt_stat(&mut w, state.as_ref());
        w.u8(HAS).u32(matched.len() as u32);
        for e in &matched {
            w.u32(e.mid);
        }
        match cols {
            Some(c) => {
                let c = columns(Some(c));
                w.u8(HAS);
                let n = matched.len().min(count);
                // The columns of the rowset, empty when it has no rows.
                let shown: Vec<u32> = matched.iter().take(n).map(|e| e.mid).collect();
                write_tag_array32(&mut w, &self.response_columns(&shown, &c, cp));
                w.u32(n as u32);
                for e in matched.iter().take(n) {
                    self.row(&mut w, e.mid, &c, cp);
                }
            }
            None => {
                w.u8(0);
            }
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn dn_to_mid(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let _reserved = r.u32()?;
        let mut names: Vec<String> = Vec::new();
        if r.u8()? != 0 {
            let n = r.u32()? as usize;
            if n > MAX_ENTRIES {
                return Err(WireError::Invalid("too many names"));
            }
            r.check_count(n, 1)?;
            for _ in 0..n {
                names.push(String::from_utf8_lossy(r.cstr()?).into_owned());
            }
        }
        read_aux(&mut r)?;
        let mut w = ok_body(ec::SUCCESS);
        w.u8(HAS).u32(names.len() as u32);
        for dn in &names {
            let mid = if dn.eq_ignore_ascii_case(&org_dn()) {
                ORG_MID
            } else {
                self.entries.iter().find(|e| e.ident.legacy_dn.eq_ignore_ascii_case(dn)).or_else(|| self.entries.iter().find(|e| e.x500.iter().any(|x| x.eq_ignore_ascii_case(dn)))).map_or(MID_UNRESOLVED, |e| e.mid)
            };
            w.u32(mid);
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }

    fn compare_mids(&self, body: &[u8]) -> WireResult<Vec<u8>> {
        let mut r = Reader::new(body);
        let _reserved = r.u32()?;
        let _state = read_opt_stat(&mut r)?;
        let (a, b) = (r.u32()?, r.u32()?);
        read_aux(&mut r)?;
        let (pa, pb) = (self.pos_of(a), self.pos_of(b));
        let mut w;
        match (pa, pb) {
            (Some(x), Some(y)) => {
                w = ok_body(ec::SUCCESS);
                w.i32(match x.cmp(&y) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                });
            }
            _ => {
                w = ok_body(NSPI_NOT_FOUND);
                w.i32(0);
            }
        }
        write_empty_aux(&mut w);
        Ok(w.into_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_smtp_with_multibyte_text_at_byte_five() {
        assert_eq!(strip_smtp("SMTP:a@b.test"), "a@b.test");
        for s in ["\u{e9}\u{e9}\u{e9}", "abcd\u{e9}", "\u{feff}smtp:x", "ab\u{1f600}", "\u{4e2d}\u{6587}"] {
            assert_eq!(strip_smtp(s), s);
        }
    }

    fn gal() -> Gal {
        let entries = [(1, "alice@example.test", "Alice Example"), (2, "bob@example.test", "Bob Builder"), (3, "alicia@example.test", "Alicia Keys")]
            .iter()
            .map(|(id, a, n)| Entry::plain(mid_for_account(*id), MailboxIdentity::new(*id, a, n, "mail.example.test")))
            .collect::<Vec<_>>();
        let mut g = Gal { entries, cpid: 1252, ns: address_list_namespace("mail.example.test"), templates: None };
        g.entries.sort_by_key(|a| a.ident.display_name.to_lowercase());
        g
    }

    /// A GAL with a room, a contact, a group and a public folder besides the users, and aliases on Alice.
    fn mixed() -> Gal {
        let mut g = gal();
        g.entries[0].addresses.push("alice.e@example.test".into());
        let mut add = |mid: u32, addr: &str, name: &str, kind: EntryKind| {
            let mut e = Entry::plain(mid, MailboxIdentity::new(0, addr, name, "mail.example.test"));
            e.kind = kind;
            g.entries.push(e);
        };
        add(0x4000_0001, "staff@example.test", "Staff", EntryKind::Group { room_list: false, dynamic: false });
        add(0x4000_0002, "dyn@example.test", "Dynamic", EntryKind::Group { room_list: false, dynamic: true });
        add(0x6000_0001, "ext@other.test", "External Person", EntryKind::Contact);
        add(0x6000_0002, "pf@example.test", "Pf", EntryKind::PublicFolder);
        add(0x10 + 9, "board@example.test", "Boardroom", EntryKind::Mailbox(AccountKind::Room));
        g
    }

    fn stat_bytes(cont: u32, cur: u32, cp: u32) -> Vec<u8> {
        let mut w = Writer::new();
        Stat { container_id: cont, current_rec: cur, code_page: cp, ..Default::default() }.write(&mut w);
        w.into_vec()
    }

    /// Decodes the row of a GetProps answer: (ErrorCode, code page, properties).
    fn get_props_answer(g: &Gal, cur: u32, cp: u32, tags: &[u32]) -> (u32, u32, Vec<(PropTag, PropValue)>) {
        let mut b = Writer::new();
        b.u32(0).u8(1).bytes(&stat_bytes(0, cur, cp)).u8(1).u32(tags.len() as u32);
        for t in tags {
            b.u32(*t);
        }
        b.u32(0);
        let resp = g.handle(Op::GetProps, b.as_slice()).unwrap();
        let mut r = Reader::new(&resp);
        assert_eq!(r.u32().unwrap(), 0, "StatusCode");
        let code = r.u32().unwrap();
        let cpid = r.u32().unwrap();
        let mut props = Vec::new();
        if r.u8().unwrap() != 0 {
            for _ in 0..r.u32().unwrap() {
                props.push(PropValue::read_tagged(&mut r, Style::Nspi).unwrap());
            }
        }
        (code, cpid, props)
    }

    fn query_rows_answer(g: &Gal, cont: u32, tags: &[u32]) -> (u32, Vec<Vec<PropValue>>) {
        let mut b = Writer::new();
        b.u32(0).u8(1).bytes(&stat_bytes(cont, 0, 1252)).u32(0).u32(100).u8(1).u32(tags.len() as u32);
        for t in tags {
            b.u32(*t);
        }
        b.u32(0);
        let resp = g.handle(Op::QueryRows, b.as_slice()).unwrap();
        let mut r = Reader::new(&resp);
        assert_eq!(r.u32().unwrap(), 0);
        let code = r.u32().unwrap();
        let mut rows = Vec::new();
        if r.u8().unwrap() != 0 {
            Stat::read(&mut r).unwrap();
            assert_eq!(r.u8().unwrap(), HAS);
            let cols = read_tag_array32(&mut r).unwrap();
            for _ in 0..r.u32().unwrap() {
                assert_eq!(r.u8().unwrap(), 0, "standard rows");
                rows.push(cols.iter().map(|c| PropValue::read(&mut r, c.ptype(), Style::Nspi).unwrap()).collect());
            }
        }
        (code, rows)
    }

    #[test]
    fn x500_addresses_name_the_entry_by_dn_and_are_proxy_addresses() {
        let mut g = mixed();
        let old = "/o=Old/ou=First Administrative Group/cn=Recipients/cn=alice";
        g.entries[0].x500.push(old.into());
        let alice = g.entries[0].mid;
        assert_eq!(dn_to_mid(&g, old), alice);
        assert_eq!(dn_to_mid(&g, &old.to_ascii_uppercase()), alice);
        assert_eq!(dn_to_mid(&g, "/o=Old/cn=Recipients/cn=nobody"), MID_UNRESOLVED);
        let (_, _, props) = get_props_answer(&g, alice, 1200, &[0x800F_101F]);
        assert_eq!(props[0].1, PropValue::MvUnicode(vec!["SMTP:alice@example.test".into(), "smtp:alice.e@example.test".into(), format!("x500:{old}")]));
    }

    fn dn_to_mid(g: &Gal, dn: &str) -> u32 {
        let mut b = Writer::new();
        b.u32(0).u8(1).u32(1).cstr(dn);
        b.u32(0);
        let resp = g.handle(Op::DnToMinId, b.as_slice()).unwrap();
        let mut r = Reader::new(&resp);
        r.skip(8).unwrap();
        assert_eq!((r.u8().unwrap(), r.u32().unwrap()), (HAS, 1));
        r.u32().unwrap()
    }

    #[test]
    fn get_template_info_answers_from_the_templates_and_reports_what_is_missing() {
        use base64::Engine;
        let mut table = vec![1, 0, 0, 0, 1, 0, 0, 0];
        let mut rec = [0u8; 36];
        rec[32..36].copy_from_slice(&44u32.to_le_bytes());
        table.extend_from_slice(&rec);
        table.extend_from_slice(&[b'A', 0, 0, 0]);
        let tsv = format!("display\t409\t0\t/o=x/cn=0\t{}\t\tEX\t\t\n", base64::engine::general_purpose::STANDARD.encode(&table));
        let mut g = gal();
        let ask = |g: &Gal, flags: u32, ty: u32, cp: u32, loc: u32| {
            let mut b = Writer::new();
            b.u32(flags).u32(ty).u8(0).u32(cp).u32(loc).u32(0);
            let resp = g.handle(Op::GetTemplateInfo, b.as_slice()).unwrap();
            let mut r = Reader::new(&resp);
            r.skip(4).unwrap();
            (r.u32().unwrap(), r.u32().unwrap(), r.u8().unwrap(), resp)
        };
        // No templates: Exchange's InvalidLocale.
        assert_eq!(ask(&g, 1, 0, 1252, 0x409).0, NSPI_INVALID_LOCALE);
        g.templates = Some(std::sync::Arc::new(crate::templates::Templates::parse(&tsv, "")));
        let (code, cp, has, resp) = ask(&g, 1 | 4 | 0x10, 0, 1252, 0x409);
        assert_eq!((code, cp, has), (0, 1252, HAS));
        // template, script, e-mail type
        assert_eq!(u32::from_le_bytes(resp[13..17].try_into().unwrap()), 3);
        assert_eq!(ask(&g, 1, 0, 1252, 0x407).0, NSPI_INVALID_LOCALE);
        assert_eq!(ask(&g, 1, 0, CP_UNICODE, 0x409).0, NSPI_INVALID_CODE_PAGE);
    }

    #[test]
    fn proxy_addresses_list_the_primary_as_upper_case_smtp() {
        let g = mixed();
        let alice = g.entries[0].mid;
        let (code, cpid, props) = get_props_answer(&g, alice, 1200, &[0x800F_101F]);
        assert_eq!((code, cpid), (ec::SUCCESS, 1200));
        assert_eq!(props[0].1, PropValue::MvUnicode(vec!["SMTP:alice@example.test".into(), "smtp:alice.e@example.test".into()]));
        // The same through the string8 flavour of the tag, in an ANSI code page.
        let (_, _, props) = get_props_answer(&g, alice, 1252, &[0x800F_101E]);
        assert_eq!(props[0].1, PropValue::MvStr8(vec![b"SMTP:alice@example.test".to_vec(), b"smtp:alice.e@example.test".to_vec()]));
        // Rows of QueryRows carry it too, and a contact lists its external address.
        let (_, rows) = query_rows_answer(&g, 0, &[0x800F_101F]);
        assert!(rows.iter().all(|r| matches!(&r[0], PropValue::MvUnicode(v) if !v.is_empty() && v[0].starts_with("SMTP:"))));
        let contact = g.entries.iter().find(|e| e.kind == EntryKind::Contact).unwrap().mid;
        assert_eq!(get_props_answer(&g, contact, 1200, &[0x800F_101F]).2[0].1, PropValue::MvUnicode(vec!["SMTP:ext@other.test".into()]));
    }

    #[test]
    fn resolve_columns_outlook_asks_are_answered_as_on_the_lab() {
        let g = gal();
        let e = &g.entries[0];
        let tags = [0x0FF9_0102, 0x39FF_001F, 0x3A71_0003, 0x0FF8_0102, 0x3902_0102];
        let (code, _, props) = get_props_answer(&g, e.mid, 1200, &tags);
        assert_eq!(code, ec::SUCCESS);
        let eid = crate::ids::address_book_entry_id_typed(&e.ident.legacy_dn, 0);
        assert_eq!(props[0].1, PropValue::Binary(eid.clone()), "record key is the permanent entry id");
        assert_eq!(props[1].1, PropValue::Unicode("alice".into()), "printable display name falls back to the alias");
        assert_eq!(props[2].1, PropValue::I32(0));
        assert_eq!(props[3].1, PropValue::Binary(crate::ids::PROVIDER_UID_ADDRESS_BOOK.to_vec()));
        assert_eq!(props[4].1, PropValue::Binary(eid));
    }

    #[test]
    fn code_page_of_the_request_is_the_code_page_of_the_answer() {
        let g = gal();
        let mid = g.entries[0].mid;
        assert_eq!(get_props_answer(&g, mid, 1200, &[0x3001_001F]).1, 1200);
        assert_eq!(get_props_answer(&g, mid, 1252, &[0x3001_001F]).1, 1252);
        assert_eq!(get_props_answer(&g, mid, 65001, &[0x3001_001F]).1, 65001);
        // A string8 value cannot be answered in the Unicode code page: ecError for the whole request.
        let (code, cpid, props) = get_props_answer(&g, mid, 1200, &[0x3001_001E]);
        assert_eq!((code, cpid, props.len()), (0x8000_4005, 1200, 0));
        // A property without a value is only that property's error.
        let (code, _, props) = get_props_answer(&g, mid, 1200, &[0x8CA8_001E, 0x3001_001F]);
        assert_eq!(code, ec::ERRORS_RETURNED);
        assert_eq!(props[0].1, PropValue::Error(ec::NOT_FOUND));
    }

    #[test]
    fn organization_object_resolves_and_lists_the_rooms_container() {
        // The lab resolves '/O=FIRST ORGANIZATION' and answers PidTagAddressBookRoomContainers.
        let g = gal();
        assert_eq!(dn_to_mid(&g, "/O=FIRST ORGANIZATION"), ORG_MID);
        assert_eq!(dn_to_mid(&g, "/o=First Organization"), ORG_MID);
        assert_eq!(dn_to_mid(&g, "/"), MID_UNRESOLVED, "no object is named '/'");
        assert_eq!(dn_to_mid(&g, "/O=FF46312B-D8AE-406C-B8E6-BC1A22A4C69E"), MID_UNRESOLVED);
        let (code, cpid, props) = get_props_answer(&g, ORG_MID, 1252, &[0x8C96_101E]);
        assert_eq!((code, cpid), (ec::SUCCESS, 1252));
        let PropValue::MvStr8(v) = &props[0].1 else { panic!("{props:?}") };
        let dn = String::from_utf8(v[0].clone()).unwrap();
        let guid = hex_upper(&g.list_guid(&ADDRESS_LISTS[ALL_ROOMS]).to_bytes_le());
        assert!(dn.starts_with("/o=NT5/ou=") && dn.ends_with(&format!("/cn={guid}")), "{dn}");
        // The Unicode flavour works in code page 1200, the ANSI one does not.
        let (code, _, props) = get_props_answer(&g, ORG_MID, 1200, &[0x8C96_101F]);
        assert_eq!((code, props[0].1.clone()), (ec::SUCCESS, PropValue::MvUnicode(vec![dn])));
        assert_eq!(get_props_answer(&g, ORG_MID, 1200, &[0x8C96_101E]).0, 0x8000_4005);
        // Other properties as on the lab.
        let (_, _, props) = get_props_answer(&g, ORG_MID, 1252, &[0x3003_001F, 0x3900_0003, 0x0FFE_0003, 0x3001_001F]);
        assert_eq!(props[0].1, PropValue::Unicode("/o=First Organization".into()));
        assert_eq!((props[1].1.clone(), props[2].1.clone(), props[3].1.clone()), (PropValue::I32(3), PropValue::I32(6), PropValue::Error(ec::NOT_FOUND)));
    }

    #[test]
    fn special_table_is_the_default_address_list_hierarchy() {
        let g = gal();
        let mut b = Writer::new();
        b.u32(HIERARCHY_UNICODE).u8(1).bytes(&stat_bytes(0, 0, 1252)).u8(1).u32(0).u32(0);
        let resp = g.handle(Op::GetSpecialTable, b.as_slice()).unwrap();
        let mut r = Reader::new(&resp);
        r.skip(8).unwrap();
        assert_eq!(r.u32().unwrap(), 1252);
        assert_eq!(r.u8().unwrap(), HAS);
        let version = r.u32().unwrap();
        assert!(version != 0 && version != 1);
        assert_eq!((r.u8().unwrap(), r.u32().unwrap()), (HAS, 7));
        let mut rows = Vec::new();
        for _ in 0..7 {
            let n = r.u32().unwrap();
            rows.push((0..n).map(|_| PropValue::read_tagged(&mut r, Style::Nspi).unwrap()).collect::<Vec<_>>());
        }
        let get = |row: usize, id: u16| rows[row].iter().find(|(t, _)| t.id() == id).map(|(_, v)| v.clone());
        let names: Vec<Option<PropValue>> = (0..7).map(|i| get(i, 0x3001)).collect();
        assert_eq!(names[0], Some(PropValue::Null), "the GAL has no display name");
        let expect = ["All Address Lists", "All Contacts", "All Distribution Lists", "All Rooms", "All Users", "Public Folders"];
        for (i, n) in expect.iter().enumerate() {
            assert_eq!(names[i + 1], Some(PropValue::Unicode((*n).into())));
        }
        let flags: Vec<_> = (0..7).map(|i| get(i, 0x3600)).collect();
        assert_eq!(flags, [9, 11, 9, 9, 521, 9, 9].map(|f| Some(PropValue::I32(f))));
        assert_eq!((0..7).map(|i| get(i, 0x3005)).collect::<Vec<_>>(), [0, 0, 1, 1, 1, 1, 1].map(|d| Some(PropValue::I32(d))));
        // Entry ids carry the container display type; children name the All Address Lists row as parent.
        let eid = |row: usize, id: u16| match get(row, id) {
            Some(PropValue::Binary(b)) => b,
            other => panic!("{other:?}"),
        };
        assert_eq!(&eid(0, 0x0FFF)[24..28], &[0, 1, 0, 0]);
        assert_eq!(eid(0, 0x0FFF), address_book_entry_id_typed("/", 0x100));
        assert_eq!(eid(1, 0x0FFF).len(), 67);
        for row in 2..7 {
            assert_eq!(eid(row, 0xFFFC), eid(1, 0x0FFF));
        }
        assert!(get(0, 0xFFFC).is_none() && get(1, 0xFFFC).is_none());
        // The version follows the rows: another deployment has other list GUIDs.
        let other = Gal { ns: address_list_namespace("other.example.test"), ..gal() };
        let resp2 = other.handle(Op::GetSpecialTable, b.as_slice()).unwrap();
        assert_ne!(resp, resp2);
    }

    #[test]
    fn containers_scope_the_rows_of_a_browse() {
        let g = mixed();
        let names = |cont: u32| -> Vec<String> {
            let (code, rows) = query_rows_answer(&g, cont, &[0x3001_001F]);
            assert_eq!(code, ec::SUCCESS, "container {cont:#x}");
            rows.into_iter().map(|r| match &r[0] {
                PropValue::Unicode(s) => s.clone(),
                v => panic!("{v:?}"),
            }).collect()
        };
        let list = |name: &str| ADDRESS_LISTS.iter().find(|l| l.name == name).unwrap().mid;
        assert_eq!(names(0).len(), g.entries.len(), "the GAL holds everything");
        assert_eq!(names(list("All Rooms")), ["Boardroom"]);
        assert_eq!(names(list("All Contacts")), ["External Person"]);
        assert_eq!(names(list("All Distribution Lists")), ["Staff"], "a dynamic group is not in the group list");
        assert_eq!(names(list("Public Folders")), ["Pf"]);
        assert_eq!(names(list("All Users")), ["Alice Example", "Alicia Keys", "Bob Builder", "Boardroom"]);
        assert!(names(list("All Address Lists")).is_empty(), "the root container has no recipients");
        // A container nobody knows is an invalid bookmark (the lab: 0x80040405).
        assert_eq!(query_rows_answer(&g, 0x1234, &[0x3001_001F]).0, NSPI_INVALID_BOOKMARK);
        // The stat of a browse names the container's size.
        let mut b = Writer::new();
        b.u32(0).u8(1).bytes(&stat_bytes(list("All Rooms"), 0, 1200)).u32(0).u32(10).u8(1).u32(1).u32(0x3001_001F).u32(0);
        let resp = g.handle(Op::QueryRows, b.as_slice()).unwrap();
        let mut r = Reader::new(&resp);
        r.skip(9).unwrap();
        let st = Stat::read(&mut r).unwrap();
        assert_eq!((st.container_id, st.total_recs, st.num_pos, st.code_page), (list("All Rooms"), 1, 1, 1200));
    }

    #[test]
    fn empty_browse_answers_no_columns() {
        // The columns of the rowset are those of its rows, none when it has no rows (the lab's empty lists).
        let g = gal();
        let mut b = Writer::new();
        b.u32(0).u8(1).bytes(&stat_bytes(ADDRESS_LISTS[1].mid, 0, 1252)).u32(0).u32(10).u8(1).u32(1).u32(0x3001_001F).u32(0);
        let resp = g.handle(Op::QueryRows, b.as_slice()).unwrap();
        assert_eq!(&resp[resp.len() - 13..], &[HAS, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn names_resolve_exactly_by_prefix_and_ambiguously() {
        let g = gal();
        assert_eq!(g.resolve("bob").len(), 1);
        assert_eq!(g.resolve("SMTP:BOB@example.test").len(), 1);
        assert_eq!(g.resolve("Builder").len(), 1, "a word of the display name");
        assert_eq!(g.resolve("ali").len(), 2, "alice and alicia");
        assert_eq!(g.resolve("alice").len(), 1, "exact alias beats the prefix of alicia");
        assert!(g.resolve("zed").is_empty());
        assert!(g.resolve("").is_empty());
    }

    #[test]
    fn a_column_no_row_has_is_announced_as_an_error() {
        // As the lab answers Outlook's QueryRows of PidTagExternalDirectoryObjectId and PidTagEntryId for a recipient:
        // the column list carries 0x8D0D000A, the row the error.
        let g = gal();
        let mut b = Writer::new();
        b.u32(0).u8(1).bytes(&stat_bytes(0, 0, 1252));
        b.u32(1).u32(g.entries[0].mid).u32(1).u8(1).u32(2).u32(0x8D0D_001F).u32(0x0FFF_0102).u32(0);
        let resp = g.handle(Op::QueryRows, b.as_slice()).unwrap();
        let mut r = Reader::new(&resp);
        assert_eq!(r.u32().unwrap(), 0);
        assert_eq!(r.u32().unwrap(), 0);
        assert_eq!(r.u8().unwrap(), HAS, "state");
        Stat::read(&mut r).unwrap();
        assert_eq!(r.u8().unwrap(), HAS, "columns present");
        assert_eq!(r.u32().unwrap(), 2);
        assert_eq!((r.u32().unwrap(), r.u32().unwrap()), (0x8D0D_000A, 0x0FFF_0102));
        assert_eq!(r.u32().unwrap(), 1, "one row");
        assert_eq!(r.u8().unwrap(), 1, "a flagged row");
        assert_eq!((r.u8().unwrap(), r.u32().unwrap()), (0x0A, 0x8004_010F));
    }

    #[test]
    fn an_equals_sign_asks_for_an_exact_match() {
        // Outlook resolves a typed address as "=SMTP:user@domain" when it sends.
        let g = mixed();
        assert_eq!(g.resolve("=SMTP:bob@example.test").iter().map(|e| e.mid).collect::<Vec<_>>(), [mid_for_account(2)]);
        assert_eq!(g.resolve("=smtp:ALICE.E@example.test").len(), 1, "a secondary proxy address");
        assert_eq!(g.resolve("=Bob Builder").len(), 1);
        assert!(g.resolve("=bo").is_empty(), "no prefix match");
        assert!(g.resolve("=").is_empty());
        assert_eq!(g.resolve("alice.e@example.test").len(), 1);
        let anr = |v: &str| Restriction::Property { op: 4, tag: PropTag::new(PR_ANR, pt::UNICODE), value: PropValue::Unicode(v.into()) };
        assert_eq!(g.entries.iter().filter(|e| filter_matches(&anr("=SMTP:bob@example.test"), e, 1252)).count(), 1);
        assert_eq!(g.entries.iter().filter(|e| filter_matches(&anr("=bo"), e, 1252)).count(), 0);
    }

    #[test]
    fn anr_filters_and_ordinary_filters_evaluate_on_entries() {
        let g = gal();
        let anr = Restriction::Property { op: 4, tag: PropTag::new(PR_ANR, pt::UNICODE), value: PropValue::Unicode("bo".into()) };
        let hits: Vec<_> = g.entries.iter().filter(|e| filter_matches(&anr, e, 1252)).collect();
        assert_eq!(hits.len(), 1);
        let content = Restriction::Content { fuzzy: 0x0001_0001, tag: PropTag::new(0x3001, pt::UNICODE), value: PropValue::Unicode("ALIC".into()) };
        assert_eq!(g.entries.iter().filter(|e| filter_matches(&content, e, 1252)).count(), 2);
        let not = Restriction::Not(Box::new(content));
        assert_eq!(g.entries.iter().filter(|e| filter_matches(&not, e, 1252)).count(), 1);
    }

    #[test]
    fn stat_navigation_moves_by_delta_and_clamps() {
        let g = gal();
        let mut body = Writer::new();
        body.u32(0).u8(1);
        Stat { current_rec: g.entries[0].mid, delta: 5, ..Default::default() }.write(&mut body);
        body.u8(1).u32(0);
        let resp = g.update_stat(body.as_slice()).unwrap();
        let mut r = Reader::new(&resp);
        r.skip(8).unwrap();
        assert_eq!(r.u8().unwrap(), HAS);
        let st = Stat::read(&mut r).unwrap();
        assert_eq!((st.current_rec, st.num_pos, st.total_recs, st.delta), (MID_END_OF_TABLE, 3, 3, 0));
        assert_eq!((r.u8().unwrap(), r.i32().unwrap()), (HAS, 3));
    }

    #[test]
    fn hostile_bodies_are_rejected() {
        let g = gal();
        for op in [Op::GetProps, Op::QueryRows, Op::ResolveNames, Op::GetSpecialTable, Op::UpdateStat, Op::SeekEntries, Op::GetMatches, Op::GetPropList, Op::DnToMinId, Op::CompareMinIds] {
            assert!(g.handle(op, &[]).is_err(), "{op:?} on an empty body");
            // Huge counts must fail, not allocate.
            let mut b = vec![0u8; 5];
            b.extend_from_slice(&u32::MAX.to_le_bytes());
            b.extend_from_slice(&[0; 40]);
            let _ = g.handle(op, &b);
        }
        let mut w = Writer::new();
        w.u32(0).u8(0).u8(0).u8(1).u32(u32::MAX);
        assert!(g.handle(Op::ResolveNames, w.as_slice()).is_err());
    }
}
