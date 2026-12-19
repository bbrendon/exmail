//! `GlobalObjectId` (MS-OXOCAL 2.2.1.27) and the iCalendar `UID` it maps to (MS-OXCICAL).
//!
//! * A UID that is the upper-case hex of a GlobalObjectId (what Outlook and Exchange write) maps back to exactly
//!   those bytes. Exchange only recognises it when it starts with the upper-case `ByteArrayID` hex
//!   (`GlobalObjectId(string)`); a lower-case copy of such a UID is a foreign UID like any other.
//! * Any other UID (Google, Apple, Thunderbird...) is wrapped as `ByteArrayID | zeros | "vCal-Uid" 01 00 00 00 |
//!   UID (UTF-8) | NUL`, and unwrapped again for export (`GlobalObjectId.Uid`).
//! * The `CleanGlobalObjectId` is the same with the instance date (year, month, day) zeroed; the iCalendar UID of
//!   every occurrence and exception of a series is the clean one.

use crate::error::{Error, Result};
use base64::Engine as _;
use chrono::{DateTime, Datelike, NaiveDate, Utc};

/// `ByteArrayID` that starts every GlobalObjectId.
pub const BYTE_ARRAY_ID: [u8; 16] = [0x04, 0x00, 0x00, 0x00, 0x82, 0x00, 0xE0, 0x00, 0x74, 0xC5, 0xB7, 0x10, 0x1A, 0x82, 0xE0, 0x08];
const VCAL_UID: &[u8] = b"vCal-Uid\x01\x00\x00\x00";
const MAX_DATA: usize = 4096;
/// Hex form of [`BYTE_ARRAY_ID`] (`SPlusGuidAsString`).
const HEX_PREFIX: &str = "040000008200E00074C5B7101A82E008";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalObjectId {
    /// Instance date of an exception (0 for the series / a single meeting).
    pub year: u16,
    pub month: u8,
    pub day: u8,
    /// `FILETIME` the object was created (0 if unknown).
    pub creation_time: u64,
    /// The 8 bytes after the creation time (zero in everything Outlook and Exchange write).
    pub reserved: [u8; 8],
    pub data: Vec<u8>,
}

fn to_filetime(t: DateTime<Utc>) -> u64 {
    // 100 ns intervals since 1601-01-01.
    ((t.timestamp() + 11_644_473_600).max(0) as u64) * 10_000_000
}

impl GlobalObjectId {
    /// Parses the bytes of a GlobalObjectId.
    // At least 40 bytes and a valid (or all zero) instance date;
    // the size field and the ByteArrayID are not checked (everything after the 40-byte header is the data).
    pub fn parse(b: &[u8]) -> Result<GlobalObjectId> {
        if b.len() < 40 {
            return Err(Error::parse("not a GlobalObjectId"));
        }
        if b.len() > 40 + MAX_DATA {
            return Err(Error::parse("GlobalObjectId size"));
        }
        let g = GlobalObjectId { year: u16::from_be_bytes([b[16], b[17]]), month: b[18], day: b[19], creation_time: u64::from_le_bytes(b[20..28].try_into().unwrap()), reserved: b[28..36].try_into().unwrap(), data: b[40..].to_vec() };
        if (g.year != 0 || g.month != 0 || g.day != 0) && NaiveDate::from_ymd_opt(i32::from(g.year), u32::from(g.month), u32::from(g.day)).is_none() {
            return Err(Error::parse("GlobalObjectId instance date"));
        }
        Ok(g)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(40 + self.data.len());
        out.extend_from_slice(&BYTE_ARRAY_ID);
        out.extend_from_slice(&self.year.to_be_bytes());
        out.push(self.month);
        out.push(self.day);
        out.extend_from_slice(&self.creation_time.to_le_bytes());
        out.extend_from_slice(&self.reserved);
        out.extend_from_slice(&(self.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.data);
        out
    }

    pub fn from_base64(s: &str) -> Result<GlobalObjectId> {
        let raw = base64::engine::general_purpose::STANDARD.decode(s.trim()).map_err(|e| Error::parse(format!("GlobalObjectId base64: {e}")))?;
        Self::parse(&raw)
    }

    pub fn to_base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.to_bytes())
    }

    /// A new id for a meeting created now: 16 random bytes of data (what Outlook does).
    pub fn new_random(now: DateTime<Utc>) -> GlobalObjectId {
        GlobalObjectId { year: 0, month: 0, day: 0, creation_time: to_filetime(now), reserved: [0; 8], data: uuid::Uuid::new_v4().as_bytes().to_vec() }
    }

    /// Wraps a foreign iCalendar UID: `"vCal-Uid" 01 00 00 00`, the UTF-8 UID, one NUL; no creation time.
    pub fn from_foreign_uid(uid: &str) -> GlobalObjectId {
        let mut data = VCAL_UID.to_vec();
        data.extend_from_slice(uid.as_bytes());
        data.push(0);
        GlobalObjectId { year: 0, month: 0, day: 0, creation_time: 0, reserved: [0; 8], data }
    }

    /// GlobalObjectId for an iCalendar UID: the hex form of an id decodes to its own bytes, anything else is wrapped.
    pub fn from_uid(uid: &str) -> GlobalObjectId {
        let u = uid.trim();
        if u.starts_with(HEX_PREFIX) && u.len().is_multiple_of(2) && u.bytes().all(|b| b.is_ascii_hexdigit()) {
            let bytes: Vec<u8> = (0..u.len()).step_by(2).filter_map(|i| u8::from_str_radix(&u[i..i + 2], 16).ok()).collect();
            if let Ok(g) = Self::parse(&bytes) {
                return g;
            }
        }
        Self::from_foreign_uid(u)
    }

    /// The iCalendar UID of this id (instance date ignored).
    pub fn uid(&self) -> String {
        if let Some(rest) = self.data.strip_prefix(VCAL_UID) {
            let text = rest.strip_suffix(&[0u8]).unwrap_or(rest);
            if !text.is_empty() {
                return match std::str::from_utf8(text) {
                    Ok(s) => s.to_owned(),
                    Err(_) => text.iter().map(|b| char::from(*b)).collect(),
                };
            }
        }
        self.clean().to_bytes().iter().map(|b| format!("{b:02X}")).collect()
    }

    /// The id with the instance date cleared.
    pub fn clean(&self) -> GlobalObjectId {
        GlobalObjectId { year: 0, month: 0, day: 0, ..self.clone() }
    }

    /// The id of one instance (exception) of the series, identified by the local date of the original occurrence.
    pub fn for_instance(&self, date: NaiveDate) -> GlobalObjectId {
        GlobalObjectId { year: date.year().clamp(0, 9999) as u16, month: date.month() as u8, day: date.day() as u8, ..self.clone() }
    }

    pub fn instance_date(&self) -> Option<NaiveDate> {
        (self.year != 0).then(|| NaiveDate::from_ymd_opt(i32::from(self.year), u32::from(self.month), u32::from(self.day))).flatten()
    }

    /// True when both ids denote the same meeting (instance dates ignored).
    pub fn same_meeting(&self, other: &GlobalObjectId) -> bool {
        self.clean() == other.clean()
    }
}

/// iCalendar UID of a calendar item: the stored UID, else the one derived from its GlobalObjectId.
pub fn uid_of_item(c: &ex_pim::CalendarItem) -> String {
    if !c.uid.is_empty() {
        return c.uid.clone();
    }
    c.global_object_id.as_deref().and_then(|g| GlobalObjectId::from_base64(g).ok()).map(|g| g.uid()).unwrap_or_default()
}

/// Sets `uid` and `global_object_id` of an imported item from an iCalendar UID.
pub fn set_ids_from_uid(c: &mut ex_pim::CalendarItem, uid: &str) {
    c.uid = uid.to_owned();
    c.global_object_id = Some(GlobalObjectId::from_uid(uid).to_base64());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_uid_round_trip() {
        let g = GlobalObjectId::from_uid("1234abcd-0000-1111@example.com");
        let b = g.to_bytes();
        assert_eq!(&b[..16], &BYTE_ARRAY_ID);
        assert_eq!(GlobalObjectId::parse(&b).unwrap().uid(), "1234abcd-0000-1111@example.com");
        assert_eq!(GlobalObjectId::from_base64(&g.to_base64()).unwrap(), g);
        assert!(b.windows(8).any(|w| w == b"vCal-Uid"));
    }

    #[test]
    fn outlook_hex_uid_round_trip() {
        let g = GlobalObjectId::new_random(Utc::now());
        let uid = g.uid();
        assert!(uid.starts_with("040000008200E00074C5B7101A82E008"));
        assert_eq!(uid.len(), 2 * (40 + 16));
        assert_eq!(GlobalObjectId::from_uid(&uid), g);
        // Exchange compares the prefix case-sensitively: a lower-case copy is a foreign UID.
        let lower = GlobalObjectId::from_uid(&uid.to_lowercase());
        assert_ne!(lower, g);
        assert_eq!(lower.uid(), uid.to_lowercase());
    }

    #[test]
    fn instance_date_is_not_part_of_the_uid() {
        let g = GlobalObjectId::new_random(Utc::now());
        let inst = g.for_instance(NaiveDate::from_ymd_opt(2026, 12, 7).unwrap());
        assert_eq!(inst.instance_date(), NaiveDate::from_ymd_opt(2026, 12, 7));
        assert_ne!(inst, g);
        assert_eq!(inst.uid(), g.uid());
        assert!(inst.same_meeting(&g));
        assert_eq!(GlobalObjectId::parse(&inst.to_bytes()).unwrap(), inst);
    }

    #[test]
    fn rejects_garbage() {
        assert!(GlobalObjectId::parse(&[1, 2, 3]).is_err());
        // Invalid instance date (month 13).
        let mut b = GlobalObjectId::from_uid("x").to_bytes();
        b[16] = 0x07;
        b[17] = 0xE9;
        b[18] = 13;
        b[19] = 1;
        assert!(GlobalObjectId::parse(&b).is_err());
        assert!(GlobalObjectId::from_base64("%%%").is_err());
        // Hex-looking UID that is not a valid id stays a foreign UID.
        let fake = format!("040000008200E00074C5B7101A82E008{}", "00".repeat(20));
        assert_eq!(GlobalObjectId::from_uid(&fake).uid(), fake);
    }

    #[test]
    fn item_helpers() {
        let mut c = ex_pim::CalendarItem::default();
        set_ids_from_uid(&mut c, "abc@x");
        assert_eq!(uid_of_item(&c), "abc@x");
        c.uid.clear();
        assert_eq!(uid_of_item(&c), "abc@x");
        assert_eq!(uid_of_item(&ex_pim::CalendarItem::default()), "");
    }

    #[test]
    fn foreign_wrapper_layout_matches_exchange() {
        // ByteArrayID, date zero, no creation time, size = stamp + UID + NUL, data.
        let b = GlobalObjectId::from_uid("abc@x").to_bytes();
        assert_eq!(&b[..16], &BYTE_ARRAY_ID);
        assert_eq!(&b[16..36], &[0u8; 20]);
        assert_eq!(u32::from_le_bytes(b[36..40].try_into().unwrap()) as usize, 12 + 5 + 1);
        assert_eq!(&b[40..52], b"vCal-Uid\x01\0\0\0");
        assert_eq!(&b[52..], b"abc@x\0");
        // A GlobalObjectId without the trailing NUL still gives the UID; non-ASCII UTF-8 round trips.
        let mut g = GlobalObjectId::from_uid("x");
        g.data.pop();
        assert_eq!(g.uid(), "x");
        assert_eq!(GlobalObjectId::from_uid("ü@x").uid(), "ü@x");
    }

    #[test]
    fn arbitrary_header_bytes_survive_a_round_trip() {
        let mut b = GlobalObjectId::new_random(Utc::now()).to_bytes();
        b[30] = 0x55; // reserved bytes are kept
        b[16] = 0x07;
        b[17] = 0xEA;
        b[18] = 2;
        b[19] = 29; // 2026-02-29 does not exist
        assert!(GlobalObjectId::parse(&b).is_err());
        b[19] = 28;
        let g = GlobalObjectId::parse(&b).unwrap();
        assert_eq!(g.to_bytes(), b);
        assert_eq!(g.instance_date(), NaiveDate::from_ymd_opt(2026, 2, 28));
        // The size field is not checked on input (Exchange keeps whatever follows the header as the data).
        let mut short = b.clone();
        short[36] = 1;
        assert_eq!(GlobalObjectId::parse(&short).unwrap().data.len(), 16);
        // Hex with the right prefix but fewer than 40 bytes is not an id: kept as a foreign UID.
        let stub = format!("{HEX_PREFIX}00");
        assert_eq!(GlobalObjectId::from_uid(&stub).uid(), stub);
    }
}
