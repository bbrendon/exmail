//! The culture sort keys and list headers of the People module: `PeopleStringUtils.ComputeSortKey` / `ComputeSortVersion` and
//! `PeopleHeaderProvider.GetHeader`, which `SyncPeople` answers for every persona and for the client's jump headers.
//!
//! Exchange's sort key is the Windows NLS sort key of the mailbox culture (`CompareInfo.GetSortKey(value, IgnoreCase |
//! IgnoreKanaType | IgnoreWidth)`, i.e. `LCMapStringEx(LCMAP_SORTKEY)`), its first 100 bytes in upper-case hex. The weights are
//! not derivable from Unicode data, so `data/nls_sortkeys.bin.z` holds the single-character sort key of every BMP code point
//! and surrogate code unit as the lab's Windows (Server 2025, NLS 6.5.2, en-US) computes it (`scripts/gen-nls-sortkeys.py`
//! says how it was taken). A string's key is composed from them the way Windows lays a key out: the primary weights, `01`,
//! one diacritic weight per primary unit (a nonspacing mark adds to the previous one, trailing `02`s dropped), `01`, the case
//! weights (none: IgnoreCase), `01`, the kana weights, `01`, the special weights of the punctuation sorted by position
//! (`FFFF - position`, weight), `00`. 8204 of 8205 lab strings (`data/nls_sortkey_vectors.txt` holds a sample) compose to the
//! lab's bytes; the prolonged sound mark (`ー`), which takes the vowel of the kana before it, does not.
//! Not covered: the tailorings of other cultures (Czech `ch`, Swedish `å`, ...): every culture sorts with the en-US table.

use std::io::Read;
use std::sync::OnceLock;

/// `PeopleStringUtils.ComputeSortVersion`: `GetNLSVersion(COMPARE_STRING)` of the culture as "{defined:X8},{nls:X8}". The lab
/// answers the same for every culture (1033, 1031, 1036, 1053).
pub(crate) const SORT_KEY_VERSION: &str = "00060502,00060502";

/// `ComputeSortKey` keeps the first 100 bytes of the key.
const KEY_BYTES: usize = 100;

static TABLE_Z: &[u8] = include_bytes!("data/nls_sortkeys.bin.z");
/// The records of the BMP, then of the 1024 high and the 1024 low surrogates.
const RECORDS: usize = 0x10000 + 2048;

struct Table {
    data: Vec<u8>,
    off: Vec<u32>,
}

/// The length of the record at `r[0..]`, `None` when the table is malformed.
fn record_len(r: &[u8]) -> Option<usize> {
    Some(match *r.first()? {
        0 | 7 => 1,
        4 => 2,
        1 | 5 => 3,
        2 => 4,
        6 => 5,
        3 => {
            let n = usize::from(*r.get(1)?);
            let m = usize::from(*r.get(2 + n)?);
            3 + n + m
        }
        _ => return None,
    })
}

/// `r` with the last 16 bits of its primary weights plus one (record `07`).
fn bump(r: &[u8]) -> Option<Vec<u8>> {
    let mut v = r.to_vec();
    let at = match r.first()? {
        1 => 1,
        3 => usize::from(*r.get(1)?),
        _ => return None,
    };
    let w = u16::from_be_bytes([*v.get(at)?, *v.get(at + 1)?]).checked_add(1)?;
    v[at..at + 2].copy_from_slice(&w.to_be_bytes());
    Some(v)
}

fn load() -> Option<Table> {
    let mut raw = Vec::new();
    flate2::read::ZlibDecoder::new(TABLE_Z).take(4 << 20).read_to_end(&mut raw).ok()?;
    let mut data = Vec::with_capacity(raw.len() * 2);
    let mut off = Vec::with_capacity(RECORDS);
    let mut prev: Vec<u8> = vec![0];
    let mut i = 0;
    while i < raw.len() && off.len() < RECORDS {
        let len = record_len(&raw[i..])?;
        let rec = if raw[i] == 7 { bump(&prev)? } else { raw.get(i..i + len)?.to_vec() };
        off.push(u32::try_from(data.len()).ok()?);
        data.extend_from_slice(&rec);
        prev = rec;
        i += len;
    }
    (off.len() == RECORDS).then_some(Table { data, off })
}

fn table() -> Option<&'static Table> {
    static T: OnceLock<Option<Table>> = OnceLock::new();
    T.get_or_init(load).as_ref()
}

/// The primary units of a record's weights: three bytes for the private use area, four for the CJK ideographs, eight for the
/// conjoining jamo, two otherwise.
fn units(p: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut i = 0;
    std::iter::from_fn(move || {
        let b = *p.get(i)?;
        let n = match b {
            0xA9..=0xAF => 3,
            0xFD => 4,
            0xC0..=0xEC if p.get(i + 2) == Some(&0xFF) => 8,
            _ => 2,
        };
        let u = p.get(i..(i + n).min(p.len()))?;
        i += n;
        Some(u)
    })
}

#[derive(Default)]
struct Key {
    primary: Vec<u8>,
    diacritic: Vec<u8>,
    kana_small: Vec<u8>,
    kana: usize,
    special: Vec<u8>,
}

impl Key {
    fn unit(&mut self, u: &[u8], d: u8) {
        self.primary.extend_from_slice(u);
        self.diacritic.push(d);
    }

    fn add(&mut self, t: &Table, index: usize) {
        let Some(&at) = t.off.get(index) else { return };
        let r = &t.data[at as usize..];
        match r[0] {
            1 => self.unit(&r[1..3], 2),
            2 => self.unit(&r[1..3], r[3]),
            3 => {
                let n = usize::from(r[1]);
                let d = &r[3 + n..3 + n + usize::from(r[2 + n])];
                for (k, u) in units(&r[2..2 + n]).enumerate() {
                    self.unit(u, d.get(k).copied().unwrap_or(2));
                }
            }
            4 => match self.diacritic.last_mut() {
                Some(last) => *last = last.wrapping_add(r[1]),
                None => self.diacritic.push(r[1]),
            },
            5 => {
                let pos = 0xFFFFu16.wrapping_sub(u16::try_from(self.primary.len() / 2).unwrap_or(u16::MAX));
                self.special.extend_from_slice(&pos.to_be_bytes());
                self.special.extend_from_slice(&r[1..3]);
            }
            6 => {
                self.unit(&r[1..3], r[3]);
                self.kana_small.push(if r[4] == 1 { 0xC4 } else { 2 });
                self.kana += 1;
            }
            _ => {}
        }
    }

    fn bytes(mut self) -> Vec<u8> {
        while self.diacritic.last() == Some(&2) {
            self.diacritic.pop();
        }
        while self.kana_small.last() == Some(&2) {
            self.kana_small.pop();
        }
        let mut out = self.primary;
        out.push(1);
        out.extend_from_slice(&self.diacritic);
        out.extend_from_slice(&[1, 1]);
        if self.kana > 0 {
            out.extend_from_slice(&self.kana_small);
            out.extend_from_slice(&[0xFF, 0x02]);
            out.extend(std::iter::repeat_n(0xC4, self.kana));
            out.push(0xFF);
            out.extend(std::iter::repeat_n(0xC4, self.kana));
            out.push(0xFF);
        }
        out.push(1);
        out.extend_from_slice(&self.special);
        out.push(0);
        out
    }
}

/// The sort key of `s`. `limit`: only the first that many bytes are wanted (the primary weights alone fill them early).
fn key_bytes(s: &str, limit: Option<usize>) -> Vec<u8> {
    let Some(t) = table() else { return Vec::new() };
    // `GetSortKey("")` has no bytes at all.
    if s.is_empty() {
        return Vec::new();
    }
    let mut k = Key::default();
    for c in s.chars() {
        let cp = c as u32;
        if cp < 0x10000 {
            k.add(t, cp as usize);
        } else {
            let v = cp - 0x10000;
            k.add(t, 0x10000 + (v >> 10) as usize);
            k.add(t, 0x10000 + 1024 + (v & 0x3FF) as usize);
        }
        if limit.is_some_and(|l| k.primary.len() >= l) {
            break;
        }
    }
    let mut out = k.bytes();
    if let Some(l) = limit {
        out.truncate(l);
    }
    out
}

/// `PeopleStringUtils.ComputeSortKey(culture, value)`: `null` stays `null`; else the first 100 bytes of the sort key in upper-case hex.
pub(crate) fn sort_key(value: &str) -> String {
    key_bytes(value, Some(KEY_BYTES)).iter().map(|b| format!("{b:02X}")).collect()
}

/// `PeopleHeaderProvider.ASCII_LOWER`, the header list of en-US and the fallback of every culture without its own list:
/// `FirstHeader` ("#", no start), "a".."z", `LastHeader` ("*", starting at "α").
const ASCII_LOWER: [(&str, &str); 27] = [
    ("a", "a"), ("b", "b"), ("c", "c"), ("d", "d"), ("e", "e"), ("f", "f"), ("g", "g"), ("h", "h"), ("i", "i"), ("j", "j"),
    ("k", "k"), ("l", "l"), ("m", "m"), ("n", "n"), ("o", "o"), ("p", "p"), ("q", "q"), ("r", "r"), ("s", "s"), ("t", "t"),
    ("u", "u"), ("v", "v"), ("w", "w"), ("x", "x"), ("y", "y"), ("z", "z"), ("*", "α"),
];

/// `PeopleHeaderProvider.GetHeader(input, culture)`: from the last header back, the first whose start the input sorts at or after
/// (`CompareInfo.Compare` with `StringCompareOptions`, i.e. the sort keys); `FirstHeader` has no start and takes the rest.
pub(crate) fn header(input: &str) -> &'static str {
    let key = key_bytes(input, None);
    for (name, start) in ASCII_LOWER.iter().rev() {
        if key.as_slice() >= key_bytes(start, None).as_slice() {
            return name;
        }
    }
    "#"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect()
    }

    /// Lab vectors: `<UTF-16LE hex> <sort key hex>` of `CompareInfo.GetSortKey(s, 25)` on the lab (en-US).
    #[test]
    fn composes_the_lab_sort_keys() {
        let mut n = 0;
        for line in include_str!("data/nls_sortkey_vectors.txt").lines() {
            let (s, k) = line.split_once(' ').unwrap_or((line, ""));
            let units: Vec<u16> = decode(s).chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            // A lone surrogate is ignorable (lab); Rust strings have none, so those vectors are skipped.
            let Ok(text) = String::from_utf16(&units) else { continue };
            assert_eq!(key_bytes(&text, None), decode(k), "{text:?}");
            n += 1;
        }
        assert!(n > 400, "{n}");
    }

    #[test]
    fn computes_the_jump_header_keys_the_lab_answers() {
        // Lab `SyncPeople` with `JumpHeaderValues`.
        assert_eq!(sort_key("#"), "071F0101010100");
        assert_eq!(sort_key("a"), "0E020101010100");
        assert_eq!(sort_key("*"), "072D0101010100");
        assert_eq!(sort_key("Müller"), "0E510E9F0E480E480E210E8A01021301010100");
        assert_eq!(sort_key("O'Brien"), "0E7C0E090E8A0E320E210E7001010101FFFE801200");
        assert_eq!(sort_key("中文"), "FDFF3C97FDFF54210101010100");
        assert_eq!(sort_key(""), "");
        assert_eq!(sort_key(&"a".repeat(77)), "0E02".repeat(50));
    }

    #[test]
    fn headers_follow_the_ascii_list() {
        assert_eq!(header("Brx Personatest"), "b");
        assert_eq!(header("Seed: Test team"), "s");
        assert_eq!(header("Ärger"), "a");
        assert_eq!(header("Zoë"), "z");
        assert_eq!(header("123"), "#");
        assert_eq!(header(""), "#");
        assert_eq!(header("(Ann)"), "#");
        assert_eq!(header("Ελένη"), "*");
        assert_eq!(header("Иван"), "*");
        assert_eq!(header("中文"), "*");
    }
}
