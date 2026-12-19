//! Store identifiers (FID/MID, LongTermID), EntryIDs and the mapping from our store's row ids.
//!
//! # ID scheme
//!
//! A MAPI id is 64 bits: a 16-bit REPLID and a 48-bit GLOBCNT. On the wire (ROP buffers, MS-OXCDATA
//! 2.2.1.1/2.2.1.2) it is the REPLID little-endian followed by the GLOBCNT as 6 big-endian bytes; the
//! MS-OXCROPS example FID `01 00 15 89 00 78 27 1E` is REPLID 1, GLOBCNT 0x15890078271E.
//!
//! We use REPLID 1 for the one database a mailbox lives in. The GLOBCNT is derived deterministically from
//! the store's `i64` row ids so no mapping table has to be persisted:
//!
//! ```text
//! GLOBCNT = (kind << 44) | row_id          kind: 1 = folder row, 2 = item row
//!                                           (kind 0 = ids allocated to clients, see client_globcnt)
//! ```
//!
//! Keeping folders and messages in different `kind` ranges makes the two id spaces disjoint (a folder with
//! row id 5 and a message with row id 5 never collide, which MAPI requires because ids share one counter),
//! while consecutive row ids stay consecutive GLOBCNTs so ICS id sets compress well.

use crate::wire::{Reader, WireError, WireResult, Writer};
use ex_core::ids as core_ids;
use uuid::Uuid;

/// The REPLID of the mailbox database this server exposes.
pub const LOCAL_REPLID: u16 = 1;

const KIND_SHIFT: u32 = 44;
const ROW_MASK: u64 = (1 << KIND_SHIFT) - 1;
const KIND_FOLDER: u64 = 1;
const KIND_ITEM: u64 = 2;

/// Largest GLOBCNT (48 bits).
pub const GLOBCNT_MAX: u64 = (1 << 48) - 1;

/// A FID or MID: REPLID plus 48-bit GLOBCNT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StoreId {
    pub replid: u16,
    pub globcnt: u64,
}

impl StoreId {
    pub const fn new(replid: u16, globcnt: u64) -> Self {
        Self { replid, globcnt: globcnt & GLOBCNT_MAX }
    }

    /// The 8 wire bytes: REPLID little-endian, GLOBCNT as 6 big-endian bytes.
    pub fn to_wire(self) -> [u8; 8] {
        let mut b = [0u8; 8];
        b[..2].copy_from_slice(&self.replid.to_le_bytes());
        b[2..].copy_from_slice(&self.globcnt.to_be_bytes()[2..]);
        b
    }

    pub fn from_wire(b: [u8; 8]) -> Self {
        let mut g = [0u8; 8];
        g[2..].copy_from_slice(&b[2..]);
        Self { replid: u16::from_le_bytes([b[0], b[1]]), globcnt: u64::from_be_bytes(g) }
    }

    pub fn write(self, w: &mut Writer) {
        w.bytes(&self.to_wire());
    }

    pub fn read(r: &mut Reader<'_>) -> WireResult<Self> {
        Ok(Self::from_wire(r.bytes(8)?.try_into().map_err(|_| WireError::Invalid("store id"))?))
    }

    /// The id as a native 64-bit integer the way Exchange holds it (the 8 wire bytes read little-endian).
    pub fn raw(self) -> u64 {
        u64::from_le_bytes(self.to_wire())
    }
}

impl std::fmt::Display for StoreId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{:012X}", self.replid, self.globcnt)
    }
}

/// A GUID plus 48-bit GLOBCNT plus 2 pad bytes (MS-OXCDATA 2.2.1.3.1), 24 bytes on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongTermId {
    pub guid: Uuid,
    pub globcnt: u64,
}

impl LongTermId {
    pub fn write(&self, w: &mut Writer) {
        w.guid(&self.guid).bytes(&self.globcnt.to_be_bytes()[2..]).u16(0);
    }

    pub fn read(r: &mut Reader<'_>) -> WireResult<Self> {
        let guid = r.guid()?;
        let mut g = [0u8; 8];
        g[2..].copy_from_slice(r.bytes(6)?);
        r.skip(2)?;
        Ok(Self { guid, globcnt: u64::from_be_bytes(g) })
    }
}

/// The GLOBCNT of a client-allocated id: the counter itself (drawn from the replica's change number sequence,
/// so it is below every row-derived GLOBCNT and never collides with one).
pub fn client_globcnt(counter: u64) -> u64 {
    counter & ROW_MASK
}

pub fn fid_for_folder_row(row: i64) -> StoreId {
    StoreId::new(LOCAL_REPLID, (KIND_FOLDER << KIND_SHIFT) | (row as u64 & ROW_MASK))
}

pub fn mid_for_item_row(row: i64) -> StoreId {
    StoreId::new(LOCAL_REPLID, (KIND_ITEM << KIND_SHIFT) | (row as u64 & ROW_MASK))
}

/// The id of an object a client created with an id of the range it reserved (RopGetLocalReplicaIds): the
/// object's imported SourceKey names it (this replica's GUID plus a GLOBCNT outside the row-derived ranges).
/// Such an object's FID/MID simply is that id; here the row id also stays valid.
pub fn client_alias(repl_guid: &Uuid, src_key: Option<&[u8]>) -> Option<StoreId> {
    let key = src_key?;
    if key.len() != 22 || Uuid::from_slice_le(&key[..16]).ok()? != *repl_guid {
        return None;
    }
    let globcnt = key[16..].iter().fold(0u64, |a, b| (a << 8) | u64::from(*b));
    (globcnt != 0 && globcnt >> KIND_SHIFT == 0).then_some(StoreId::new(LOCAL_REPLID, globcnt))
}

/// The SourceKey an id of a client's reserved range stands for (see `client_alias`); `None` for other ids.
pub fn client_source_key(repl_guid: &Uuid, id: StoreId) -> Option<Vec<u8>> {
    if id.replid != LOCAL_REPLID || id.globcnt == 0 || id.globcnt >> KIND_SHIFT != 0 {
        return None;
    }
    let mut k = repl_guid.to_bytes_le().to_vec();
    k.extend_from_slice(&id.globcnt.to_be_bytes()[2..]);
    Some(k)
}

/// Resolves a FID received from a client to a folder row id. `None` for ids of another replica or kind.
pub fn folder_from_fid(id: StoreId) -> Option<i64> {
    if id.replid != LOCAL_REPLID {
        return None;
    }
    let (kind, n) = (id.globcnt >> KIND_SHIFT, id.globcnt & ROW_MASK);
    (kind == KIND_FOLDER && n > 0).then_some(n as i64)
}

/// Resolves a MID received from a client to an item row id.
pub fn item_from_mid(id: StoreId) -> Option<i64> {
    if id.replid != LOCAL_REPLID {
        return None;
    }
    let (kind, n) = (id.globcnt >> KIND_SHIFT, id.globcnt & ROW_MASK);
    (kind == KIND_ITEM && n > 0).then_some(n as i64)
}

/// The identities of one mailbox as MAPI sees them.
#[derive(Debug, Clone)]
pub struct MailboxIdentity {
    pub account_id: i64,
    pub address: String,
    pub display_name: String,
    /// `PidTagMailboxGuid` / EntryID provider UID of everything in the mailbox.
    pub mailbox_guid: Uuid,
    /// The REPLGUID that REPLID 1 maps to (our "database GUID"), derived from the mailbox GUID.
    pub repl_guid: Uuid,
    pub legacy_dn: String,
    pub server_short_name: String,
}

impl MailboxIdentity {
    pub fn new(account_id: i64, address: &str, display_name: &str, hostname: &str) -> Self {
        let mailbox_guid = core_ids::mailbox_guid(address);
        Self {
            account_id,
            address: address.to_owned(),
            display_name: display_name.to_owned(),
            mailbox_guid,
            repl_guid: Uuid::new_v5(&mailbox_guid, b"replguid:1"),
            legacy_dn: core_ids::legacy_dn(address),
            server_short_name: hostname.split('.').next().unwrap_or(hostname).to_ascii_uppercase(),
        }
    }

    /// REPLID to REPLGUID (RopLongTermIdFromId).
    pub fn guid_for_replid(&self, replid: u16) -> Option<Uuid> {
        (replid == LOCAL_REPLID).then_some(self.repl_guid)
    }

    /// REPLGUID to REPLID (RopIdFromLongTermId).
    pub fn replid_for_guid(&self, guid: &Uuid) -> Option<u16> {
        (*guid == self.repl_guid).then_some(LOCAL_REPLID)
    }

    pub fn long_term_id(&self, id: StoreId) -> Option<LongTermId> {
        Some(LongTermId { guid: self.guid_for_replid(id.replid)?, globcnt: id.globcnt })
    }

    pub fn id_from_long_term(&self, l: &LongTermId) -> Option<StoreId> {
        Some(StoreId::new(self.replid_for_guid(&l.guid)?, l.globcnt))
    }

    /// The server's DN as used in the store EntryID and the "private MDB" DN.
    pub fn server_dn(&self) -> String {
        format!(
            "/o={}/ou={}/cn=Configuration/cn=Servers/cn={}",
            core_ids::ORG_NAME,
            core_ids::ADMIN_GROUP,
            self.server_short_name
        )
    }

    /// The Folder EntryID (MS-OXCDATA 2.2.4.1), 46 bytes.
    pub fn folder_entry_id(&self, fid: StoreId) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(0).guid(&self.mailbox_guid).u16(ENTRYID_TYPE_PRIVATE_FOLDER);
        w.guid(&self.guid_for_replid(fid.replid).unwrap_or(self.repl_guid)).bytes(&fid.globcnt.to_be_bytes()[2..]).u16(0);
        w.into_vec()
    }

    /// The Message EntryID (MS-OXCDATA 2.2.4.2), 70 bytes.
    pub fn message_entry_id(&self, fid: StoreId, mid: StoreId) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(0).guid(&self.mailbox_guid).u16(ENTRYID_TYPE_PRIVATE_MESSAGE);
        w.guid(&self.guid_for_replid(fid.replid).unwrap_or(self.repl_guid)).bytes(&fid.globcnt.to_be_bytes()[2..]).u16(0);
        w.guid(&self.guid_for_replid(mid.replid).unwrap_or(self.repl_guid)).bytes(&mid.globcnt.to_be_bytes()[2..]).u16(0);
        w.into_vec()
    }

    /// The mailbox Store Object EntryID (MS-OXCDATA 2.2.4.3).
    pub fn store_entry_id(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(0).bytes(&PROVIDER_UID_STORE).u8(0).u8(0);
        w.bytes(b"emsmdb.dll\0\0\0\0");
        w.u32(0).bytes(&PROVIDER_UID_WRAPPED_MAILBOX).u32(0x0C);
        w.cstr(&self.server_short_name);
        w.cstr(&self.legacy_dn);
        w.into_vec()
    }

    /// The Address Book EntryID of this mailbox's own directory object (MS-OXCDATA 2.2.5.2).
    pub fn address_book_entry_id(&self) -> Vec<u8> {
        address_book_entry_id(&self.legacy_dn)
    }
}

pub const ENTRYID_TYPE_PRIVATE_FOLDER: u16 = 0x0001;
pub const ENTRYID_TYPE_PRIVATE_MESSAGE: u16 = 0x0007;

/// `38A1BB1005E5101AA1BB08002B2A56C2`: the provider UID of store (wrapped) EntryIDs.
pub const PROVIDER_UID_STORE: [u8; 16] =
    [0x38, 0xA1, 0xBB, 0x10, 0x05, 0xE5, 0x10, 0x1A, 0xA1, 0xBB, 0x08, 0x00, 0x2B, 0x2A, 0x56, 0xC2];
/// `1B55FA20AA6611CD9BC800AA002FC45A`: wrapped provider UID for a mailbox store.
pub const PROVIDER_UID_WRAPPED_MAILBOX: [u8; 16] =
    [0x1B, 0x55, 0xFA, 0x20, 0xAA, 0x66, 0x11, 0xCD, 0x9B, 0xC8, 0x00, 0xAA, 0x00, 0x2F, 0xC4, 0x5A];
/// `DCA740C8C042101AB4B908002B2FE182`: provider UID of address book (NSPI) EntryIDs.
pub const PROVIDER_UID_ADDRESS_BOOK: [u8; 16] =
    [0xDC, 0xA7, 0x40, 0xC8, 0xC0, 0x42, 0x10, 0x1A, 0xB4, 0xB9, 0x08, 0x00, 0x2B, 0x2F, 0xE1, 0x82];

/// Address Book / NSPI permanent EntryID of a mail user with the given X500 DN.
pub fn address_book_entry_id(dn: &str) -> Vec<u8> {
    address_book_entry_id_typed(dn, 0)
}

/// The same with the object's display type.
pub fn address_book_entry_id_typed(dn: &str, display_type: i32) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(0).bytes(&PROVIDER_UID_ADDRESS_BOOK).u32(1).u32(display_type as u32);
    w.cstr(dn);
    w.into_vec()
}

/// `812B1FA4BEA310199D6E00DD010F5402`: provider UID of one-off EntryIDs.
pub const PROVIDER_UID_ONE_OFF: [u8; 16] =
    [0x81, 0x2B, 0x1F, 0xA4, 0xBE, 0xA3, 0x10, 0x19, 0x9D, 0x6E, 0x00, 0xDD, 0x01, 0x0F, 0x54, 0x02];

/// The legacyExchangeDN an EntryID names, for the two forms Exchange accepts as an `EX` participant: an Address Book
/// EntryID (the DN after the 28-byte header) and a one-off EntryID of address type `EX`. Any other EntryID (one-off
/// SMTP, store, empty) names none.
pub fn entry_id_legacy_dn(b: &[u8]) -> Option<String> {
    let dn = if b.len() >= 29 && b[4..20] == PROVIDER_UID_ADDRESS_BOOK {
        let rest = &b[28..];
        let end = rest.iter().position(|c| *c == 0)?;
        String::from_utf8_lossy(&rest[..end]).into_owned()
    } else if b.len() >= 24 && b[4..20] == PROVIDER_UID_ONE_OFF {
        let unicode = u16::from_le_bytes([b[22], b[23]]) & 0x8000 != 0;
        let mut rest = &b[24..];
        let mut next = || -> Option<String> {
            let (text, used) = if unicode {
                let units: Vec<u16> = rest.chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                let n = units.iter().position(|u| *u == 0)?;
                (String::from_utf16_lossy(&units[..n]), n * 2 + 2)
            } else {
                let n = rest.iter().position(|c| *c == 0)?;
                (String::from_utf8_lossy(&rest[..n]).into_owned(), n + 1)
            };
            rest = &rest[used..];
            Some(text)
        };
        let _display = next()?;
        let kind = next()?;
        let address = next()?;
        if !kind.eq_ignore_ascii_case("EX") {
            return None;
        }
        address
    } else {
        return None;
    };
    (!dn.is_empty()).then_some(dn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oxcrops_example_fid_wire_form() {
        let b = [0x01, 0x00, 0x15, 0x89, 0x00, 0x78, 0x27, 0x1E];
        let id = StoreId::from_wire(b);
        assert_eq!(id, StoreId::new(1, 0x1589_0078_271E));
        assert_eq!(id.to_wire(), b);
        // As Exchange holds it natively, the GLOBCNT bytes appear swapped.
        assert_eq!(id.raw(), 0x1E27_7800_8915_0001);
        let mut w = Writer::new();
        id.write(&mut w);
        assert_eq!(StoreId::read(&mut Reader::new(w.as_slice())).unwrap(), id);
        assert!(StoreId::read(&mut Reader::new(&b[..7])).is_err());
    }

    #[test]
    fn row_ids_map_to_disjoint_stable_ids() {
        let f = fid_for_folder_row(5);
        let m = mid_for_item_row(5);
        assert_ne!(f, m);
        assert_eq!(f.replid, 1);
        assert_eq!(folder_from_fid(f), Some(5));
        assert_eq!(item_from_mid(m), Some(5));
        // Kinds do not cross over.
        assert_eq!(folder_from_fid(m), None);
        assert_eq!(item_from_mid(f), None);
        // Consecutive rows are consecutive GLOBCNTs.
        assert_eq!(mid_for_item_row(6).globcnt, m.globcnt + 1);
        // Pinned: ids handed to clients must never change between versions.
        assert_eq!(f.to_wire(), [0x01, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x05]);
        assert_eq!(m.to_wire(), [0x01, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x05]);
    }

    #[test]
    fn foreign_ids_are_rejected() {
        assert_eq!(folder_from_fid(StoreId::new(1, 0)), None);
        assert_eq!(folder_from_fid(StoreId::new(1, 99)), None);
        assert_eq!(folder_from_fid(StoreId::new(2, fid_for_folder_row(1).globcnt)), None);
        assert_eq!(item_from_mid(StoreId::new(1, 2 << 44)), None);
        assert_eq!(item_from_mid(StoreId::new(0x7777, mid_for_item_row(1).globcnt)), None);
        let g = Uuid::from_u128(0x0123_4567_89ab_cdef_0011_2233_4455_6677);
        let client = StoreId::new(LOCAL_REPLID, 0x0003_031C);
        let key = client_source_key(&g, client).unwrap();
        assert_eq!(key.len(), 22);
        assert_eq!(client_alias(&g, Some(&key)), Some(client));
        assert_eq!(client_source_key(&g, fid_for_folder_row(3)), None);
        let row_key = { let mut k = g.to_bytes_le().to_vec(); k.extend_from_slice(&fid_for_folder_row(3).globcnt.to_be_bytes()[2..]); k };
        assert_eq!(client_alias(&g, Some(&row_key)), None);
        assert_eq!(client_alias(&Uuid::nil(), Some(&key)), None);
    }

    #[test]
    fn long_term_ids() {
        let me = MailboxIdentity::new(1, "bob@example.com", "Bob", "mail.example.com");
        let fid = fid_for_folder_row(42);
        let l = me.long_term_id(fid).unwrap();
        assert_eq!(l.guid, me.repl_guid);
        assert_ne!(me.repl_guid, me.mailbox_guid);
        let mut w = Writer::new();
        l.write(&mut w);
        assert_eq!(w.len(), 24);
        assert_eq!(&w.as_slice()[22..], &[0, 0]);
        let back = LongTermId::read(&mut Reader::new(w.as_slice())).unwrap();
        assert_eq!(me.id_from_long_term(&back), Some(fid));
        // Unknown replica or GUID.
        assert!(me.long_term_id(StoreId::new(2, 1)).is_none());
        assert!(me.id_from_long_term(&LongTermId { guid: Uuid::nil(), globcnt: 1 }).is_none());
    }

    #[test]
    fn entry_ids_have_spec_sizes_and_layout() {
        let me = MailboxIdentity::new(1, "bob@example.com", "Bob", "mail.example.com");
        let fid = fid_for_folder_row(3);
        let f = me.folder_entry_id(fid);
        assert_eq!(f.len(), 46);
        assert_eq!(&f[..4], &[0; 4]);
        assert_eq!(&f[4..20], &me.mailbox_guid.to_bytes_le());
        assert_eq!(&f[20..22], &[1, 0]);
        assert_eq!(&f[22..38], &me.repl_guid.to_bytes_le());
        assert_eq!(&f[38..44], &fid.globcnt.to_be_bytes()[2..]);
        assert_eq!(&f[44..], &[0, 0]);
        let m = me.message_entry_id(fid, mid_for_item_row(9));
        assert_eq!(m.len(), 70);
        assert_eq!(&m[20..22], &[7, 0]);
        let s = me.store_entry_id();
        assert_eq!(&s[4..20], &PROVIDER_UID_STORE);
        assert_eq!(&s[22..36], b"emsmdb.dll\0\0\0\0");
        assert_eq!(&s[36..40], &[0; 4]);
        assert_eq!(&s[40..56], &PROVIDER_UID_WRAPPED_MAILBOX);
        assert_eq!(&s[56..60], &[0x0C, 0, 0, 0]);
        let tail = &s[60..];
        assert!(tail.starts_with(b"MAIL\0/o=First Organization/"));
        assert_eq!(*s.last().unwrap(), 0);
        let ab = me.address_book_entry_id();
        assert_eq!(&ab[4..20], &PROVIDER_UID_ADDRESS_BOOK);
        assert_eq!(&ab[20..24], &[1, 0, 0, 0]);
        assert!(ab.ends_with(b"-bob\0"));
    }
    #[test]
    fn entry_ids_name_a_legacy_dn_only_as_address_book_or_one_off_ex_entries() {
        let dn = "/o=Org/ou=Grp/cn=Recipients/cn=abc-sue";
        assert_eq!(entry_id_legacy_dn(&address_book_entry_id_typed(dn, 1)).as_deref(), Some(dn));
        let one_off = |unicode: bool, kind: &str, addr: &str| {
            let mut b = vec![0, 0, 0, 0];
            b.extend_from_slice(&PROVIDER_UID_ONE_OFF);
            b.extend_from_slice(&[0, 0]);
            b.extend_from_slice(&(if unicode { 0x8000u16 } else { 0 }).to_le_bytes());
            for s in ["Sue", kind, addr] {
                if unicode {
                    s.encode_utf16().chain([0]).for_each(|c| b.extend_from_slice(&c.to_le_bytes()));
                } else {
                    b.extend_from_slice(s.as_bytes());
                    b.push(0);
                }
            }
            b
        };
        assert_eq!(entry_id_legacy_dn(&one_off(true, "EX", dn)).as_deref(), Some(dn));
        assert_eq!(entry_id_legacy_dn(&one_off(false, "ex", dn)).as_deref(), Some(dn));
        assert_eq!(entry_id_legacy_dn(&one_off(true, "SMTP", "sue@x.test")), None);
        assert_eq!(entry_id_legacy_dn(&[]), None);
        assert_eq!(entry_id_legacy_dn(&address_book_entry_id_typed("", 1)), None);
        assert_eq!(entry_id_legacy_dn(&one_off(true, "EX", dn)[..30]), None);
    }
}
