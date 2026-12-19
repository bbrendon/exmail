//! Property value helpers shared by the object views: the overlay codec, type coercion, time conversion and
//! the address-related binary structures (one-off entry ids, search keys).

use crate::props::{PropTag, PropValue, Style, decode_string8, encode_string8, pt};
use crate::wire::{Reader, Writer};
use chrono::{DateTime, TimeZone, Utc};
use ex_store::PropBlob;
use std::collections::BTreeMap;
use uuid::Uuid;

/// One value per property id; the value carries its own type.
pub type PropMap = BTreeMap<u16, PropValue>;

/// Overlay storage form: tag (id and type) plus the value in the 32-bit-count dialect, which cannot truncate.
pub fn to_blob(id: u16, v: &PropValue) -> PropBlob {
    let mut w = Writer::new();
    v.write(&mut w, Style::Nspi);
    PropBlob { tag: PropTag::new(id, v.ptype()).0, value: w.into_vec() }
}

/// Decodes overlay blobs, silently dropping any that do not parse (a value written by a newer version).
pub fn from_blobs(blobs: &[PropBlob]) -> PropMap {
    let mut m = PropMap::new();
    for b in blobs {
        let tag = PropTag(b.tag);
        let mut r = Reader::new(&b.value);
        if let Ok(v) = PropValue::read(&mut r, tag.ptype(), Style::Nspi) {
            m.insert(tag.id(), v);
        }
    }
    m
}

/// Converts a stored value to what the client asked for. `None` means "this property has no such type".
pub fn coerce(v: &PropValue, want: PropTag, cpid: u32) -> Option<PropValue> {
    let wt = want.ptype();
    if wt == pt::UNSPECIFIED || wt == v.ptype() {
        return Some(v.clone());
    }
    Some(match (v, wt) {
        (PropValue::Unicode(s), pt::STRING8) => PropValue::Str8(encode_string8(s, cpid)),
        (PropValue::Str8(b), pt::UNICODE) => PropValue::Unicode(decode_string8(b, cpid)),
        (PropValue::MvUnicode(l), x) if x == pt::MV | pt::STRING8 => PropValue::MvStr8(l.iter().map(|s| encode_string8(s, cpid)).collect()),
        (PropValue::MvStr8(l), x) if x == pt::MV | pt::UNICODE => PropValue::MvUnicode(l.iter().map(|b| decode_string8(b, cpid)).collect()),
        // PtypInteger32 and PtypInteger64 and Boolean are not interchangeable on the wire, but clients ask for
        // PT_I8 variants of 32-bit sizes (MESSAGE_SIZE_EXTENDED) and booleans as shorts; be lenient there.
        (PropValue::I32(n), pt::I8) => PropValue::I64(i64::from(*n)),
        (PropValue::I64(n), pt::LONG) => PropValue::I32(*n as i32),
        _ => return None,
    })
}

/// The text of a PidTagHtml value, whose bytes are in the Internet code page of the item (`cpid`, PidTagInternetCodepage).
// Bytes that are UTF-8 beyond ASCII are
// read as UTF-8 whatever the client names: exmail stores bodies as UTF-8, and Outlook returns one it downloaded without a
// code page unchanged, under the code page it guessed.
pub fn html_text(b: &[u8], cpid: Option<i64>) -> String {
    let utf8 = std::str::from_utf8(b);
    if let Ok(s) = utf8
        && (!s.is_ascii() || !cpid.is_some_and(|c| (50220..=52936).contains(&c)))
    {
        return s.to_owned();
    }
    let label = match cpid {
        // Outlook writes Windows-1252 characters under the Latin-1 code pages too.
        None | Some(0 | 1252 | 20127 | 28591 | 65001) => "windows-1252".to_owned(),
        Some(c @ 1250..=1258) => format!("windows-{c}"),
        Some(c @ 28592..=28606) => format!("iso-8859-{}", c - 28590),
        Some(874) => "windows-874".into(),
        Some(932) => "shift_jis".into(),
        Some(936) => "gbk".into(),
        Some(949) => "euc-kr".into(),
        Some(950) => "big5".into(),
        Some(20866) => "koi8-r".into(),
        Some(21866) => "koi8-u".into(),
        Some(50220..=50222) => "iso-2022-jp".into(),
        Some(50225) => "iso-2022-kr".into(),
        Some(51932) => "euc-jp".into(),
        Some(51949) => "euc-kr".into(),
        Some(52936) => "hz-gb-2312".into(),
        Some(54936) => "gb18030".into(),
        Some(_) => "windows-1252".into(),
    };
    match mail_parser::decoders::charsets::charset_decoder(label.as_bytes()) {
        Some(decode) => decode(b),
        None => String::from_utf8_lossy(b).into_owned(),
    }
}

/// Property values returned in tables are cut to 510 bytes (MS-OXCTABL 2.2.2.5.2).
pub fn truncate_table_value(v: PropValue) -> PropValue {
    match v {
        PropValue::Unicode(s) if s.encode_utf16().count() * 2 > 508 => {
            let units: Vec<u16> = s.encode_utf16().take(254).collect();
            PropValue::Unicode(String::from_utf16_lossy(&units))
        }
        PropValue::Str8(mut b) if b.len() > 509 => {
            b.truncate(509);
            PropValue::Str8(b)
        }
        PropValue::Binary(mut b) if b.len() > 510 => {
            b.truncate(510);
            PropValue::Binary(b)
        }
        other => other,
    }
}

/// 100 ns intervals between 1601-01-01 and 1970-01-01.
const FILETIME_EPOCH_OFFSET: i64 = 11_644_473_600;

pub fn filetime(t: DateTime<Utc>) -> u64 {
    let secs = t.timestamp() + FILETIME_EPOCH_OFFSET;
    (secs.max(0) as u64) * 10_000_000 + u64::from(t.timestamp_subsec_nanos() / 100)
}

pub fn from_filetime(ft: u64) -> Option<DateTime<Utc>> {
    let secs = (ft / 10_000_000) as i64 - FILETIME_EPOCH_OFFSET;
    let nanos = ((ft % 10_000_000) * 100) as u32;
    Utc.timestamp_opt(secs, nanos).single()
}

/// Splits `Name <addr>` or a bare address.
pub fn split_address(s: &str) -> (String, String) {
    let s = s.trim();
    if let (Some(l), Some(r)) = (s.rfind('<'), s.rfind('>'))
        && l < r
    {
        let name = s[..l].trim().trim_matches('"').trim().to_owned();
        return (name, s[l + 1..r].trim().to_owned());
    }
    (String::new(), s.to_owned())
}

/// The first address of a header-like list (`a@x, B <b@y>`).
pub fn first_address(list: &str) -> (String, String) {
    split_address(list.split(',').next().unwrap_or(""))
}

/// `SMTP:ADDRESS\0`, the search key of a one-off recipient.
pub fn smtp_search_key(addr: &str) -> Vec<u8> {
    let mut v = b"SMTP:".to_vec();
    v.extend(addr.to_ascii_uppercase().bytes());
    v.push(0);
    v
}

/// MUIDOOP: the provider UID of one-off entry ids (MS-OXCDATA 2.2.5.1).
const PROVIDER_ONE_OFF: [u8; 16] = [0x81, 0x2B, 0x1F, 0xA4, 0xBE, 0xA3, 0x10, 0x19, 0x9D, 0x6E, 0x00, 0xDD, 0x01, 0x0F, 0x54, 0x02];

/// A one-off EntryID (MS-OXCDATA 2.2.5.1): display name, address type and address, all Unicode.
pub fn one_off_entry_id(name: &str, addr_type: &str, addr: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(0).bytes(&PROVIDER_ONE_OFF).u16(0).u16(0x8000);
    w.utf16z(name).utf16z(addr_type).utf16z(addr);
    w.into_vec()
}

/// Reads display name, address type and address back out of a one-off EntryID.
pub fn parse_one_off(b: &[u8]) -> Option<(String, String, String)> {
    let mut r = Reader::new(b);
    r.u32().ok()?;
    if r.bytes(16).ok()? != PROVIDER_ONE_OFF {
        return None;
    }
    r.u16().ok()?;
    let flags = r.u16().ok()?;
    if flags & 0x8000 != 0 {
        Some((r.utf16z().ok()?, r.utf16z().ok()?, r.utf16z().ok()?))
    } else {
        Some((r.cstr_lossy().ok()?, r.cstr_lossy().ok()?, r.cstr_lossy().ok()?))
    }
}

/// A FlatEntryList (MS-OXCDATA 2.3.3): the count, the size, every entry with its size and padded to four bytes.
pub fn flat_entry_list(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut body = Vec::new();
    for e in entries {
        body.extend((e.len() as u32).to_le_bytes());
        body.extend_from_slice(e);
        body.resize(body.len().next_multiple_of(4), 0);
    }
    let mut out = (entries.len() as u32).to_le_bytes().to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

/// The entries of a FlatEntryList, as far as it is well formed.
pub fn parse_flat_entry_list(b: &[u8]) -> Vec<&[u8]> {
    let mut rest = b.get(8..).unwrap_or_default();
    let mut out = Vec::new();
    while let Some((n, tail)) = rest.split_first_chunk::<4>() {
        let n = u32::from_le_bytes(*n) as usize;
        let Some(e) = tail.get(..n) else { break };
        if out.len() >= 1000 {
            break;
        }
        out.push(e);
        rest = tail.get(n.next_multiple_of(4)..).unwrap_or_default();
    }
    out
}

/// A 22-byte XID: a GUID and a 6-byte big-endian local id (used for change keys and source keys).
pub fn xid(guid: &Uuid, local: u64) -> Vec<u8> {
    let mut v = guid.to_bytes_le().to_vec();
    v.extend_from_slice(&local.to_be_bytes()[2..]);
    v
}

/// A PredecessorChangeList with one entry (SizedXid: length byte plus XID).
pub fn pcl(guid: &Uuid, change_number: u64) -> Vec<u8> {
    let x = xid(guid, change_number);
    let mut v = vec![x.len() as u8];
    v.extend(x);
    v
}

/// Strips `RE: `, `FW: ` and similar prefixes (MS-OXCMSG 2.2.1.9): returns `(prefix, normalized)`.
/// A prefix is up to three characters followed by a colon and a space; the normalized subject keeps the rest.
pub fn split_subject(subject: &str) -> (String, String) {
    let head: Vec<char> = subject.chars().take(5).collect();
    if let Some(p) = head.iter().position(|c| *c == ':')
        && (1..=3).contains(&p)
        && head[..p].iter().all(|c| c.is_alphanumeric())
        && head.get(p + 1) == Some(&' ')
    {
        let prefix: String = subject.chars().take(p + 2).collect();
        let rest: String = subject.chars().skip(p + 2).collect();
        return (prefix, rest);
    }
    (String::new(), subject.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_round_trip_keeps_big_values() {
        let big = PropValue::Binary(vec![7; 100_000]);
        let b = to_blob(0x6001, &big);
        assert_eq!(b.tag, 0x6001_0102);
        let m = from_blobs(&[b, to_blob(0x6002, &PropValue::Unicode("héllo".into())), PropBlob { tag: 0x6003_0003, value: vec![1] }]);
        assert_eq!(m[&0x6001], big);
        assert_eq!(m[&0x6002], PropValue::Unicode("héllo".into()));
        assert!(!m.contains_key(&0x6003), "truncated value is dropped");
    }

    #[test]
    fn coercion_between_string_types() {
        let u = PropValue::Unicode("é".into());
        assert_eq!(coerce(&u, PropTag::new(1, pt::UNICODE), 1252), Some(u.clone()));
        assert_eq!(coerce(&u, PropTag::new(1, pt::STRING8), 1252), Some(PropValue::Str8(vec![0xE9])));
        assert_eq!(coerce(&u, PropTag::new(1, pt::UNSPECIFIED), 1252), Some(u.clone()));
        assert_eq!(coerce(&u, PropTag::new(1, pt::LONG), 1252), None);
        assert_eq!(coerce(&PropValue::I32(5), PropTag::new(1, pt::I8), 1252), Some(PropValue::I64(5)));
    }

    #[test]
    fn filetime_conversion() {
        let t = Utc.with_ymd_and_hms(2026, 12, 3, 10, 0, 0).unwrap();
        assert_eq!(from_filetime(filetime(t)), Some(t));
        assert_eq!(filetime(Utc.timestamp_opt(0, 0).unwrap()), 116_444_736_000_000_000);
    }

    #[test]
    fn addresses_and_entry_ids() {
        assert_eq!(split_address("\"Al B\" <al@x.test>"), ("Al B".into(), "al@x.test".into()));
        assert_eq!(split_address("al@x.test"), (String::new(), "al@x.test".into()));
        assert_eq!(first_address("a@x.test, B <b@y.test>").1, "a@x.test");
        let e = one_off_entry_id("Al", "SMTP", "al@x.test");
        assert_eq!(parse_one_off(&e), Some(("Al".into(), "SMTP".into(), "al@x.test".into())));
        assert_eq!(smtp_search_key("a@b.c"), b"SMTP:A@B.C\0");
        assert_eq!(parse_one_off(&[0; 10]), None);
    }

    #[test]
    fn subject_prefix_split() {
        assert_eq!(split_subject("RE: Hello"), ("RE: ".into(), "Hello".into()));
        assert_eq!(split_subject("FW: x"), ("FW: ".into(), "x".into()));
        assert_eq!(split_subject("Hello: world"), (String::new(), "Hello: world".into()));
        assert_eq!(split_subject("Plain"), (String::new(), "Plain".into()));
        assert_eq!(split_subject("A:b"), (String::new(), "A:b".into()));
        assert_eq!(split_subject(""), (String::new(), String::new()));
    }

    #[test]
    fn table_values_are_cut_at_510_bytes() {
        let long = PropValue::Unicode("x".repeat(400));
        let PropValue::Unicode(s) = truncate_table_value(long) else { panic!() };
        assert_eq!(s.len(), 254);
        assert_eq!(truncate_table_value(PropValue::Binary(vec![0; 600])), PropValue::Binary(vec![0; 510]));
        assert_eq!(truncate_table_value(PropValue::I32(3)), PropValue::I32(3));
    }
}
