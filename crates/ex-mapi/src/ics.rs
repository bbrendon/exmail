//! ICS identifier sets (MS-OXCFXICS 2.2.2): GLOBSETs, REPLID- and REPLGUID-based IDSETs, and the ICS state
//! (CnsetSeen, CnsetSeenFAI, CnsetRead, IdsetGiven) built from them.
//!
//! A GLOBSET is a set of 48-bit GLOBCNT values written as a small stack machine over the six big-endian
//! bytes of a value (2.2.2.6):
//!
//! ```text
//! 0x01..0x06 n   Push: n common high bytes follow; at six bytes on the stack the value is a singleton and
//!                the push is undone again by itself
//! 0x42 s m       Bitmask: needs five bytes on the stack; s is the low byte of a member, bit i of m means
//!                s + 1 + i is a member too
//! 0x50           Pop the last push
//! 0x52 lo hi     Range: lo and hi with (6 - stack depth) bytes each
//! 0x00           End: the stack must be empty
//! ```
//!
//! The decoder accepts every command; the encoder writes minimal Push/Range/Pop sequences (and a Bitmask for
//! sparse groups that fit in one) the way Exchange does.

use crate::wire::{Reader, WireError, WireResult, Writer};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const GLOBCNT_MAX: u64 = (1 << 48) - 1;

/// A set of GLOBCNT values as sorted, disjoint, non-adjacent inclusive ranges.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Idset {
    ranges: Vec<(u64, u64)>,
}

impl Idset {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a set from arbitrary values (sorts and coalesces).
    pub fn from_values(values: impl IntoIterator<Item = u64>) -> Self {
        let mut v: Vec<u64> = values.into_iter().collect();
        v.sort_unstable();
        v.dedup();
        let mut s = Self::new();
        for x in v {
            match s.ranges.last_mut() {
                Some(last) if last.1 + 1 == x => last.1 = x,
                _ => s.ranges.push((x, x)),
            }
        }
        s
    }

    /// Builds a set from arbitrary ranges.
    pub fn from_ranges(ranges: impl IntoIterator<Item = (u64, u64)>) -> Self {
        let mut v: Vec<(u64, u64)> = ranges.into_iter().filter(|(a, b)| a <= b).collect();
        v.sort_unstable();
        let mut s = Self::new();
        for (a, b) in v {
            match s.ranges.last_mut() {
                Some(last) if a <= last.1.saturating_add(1) => last.1 = last.1.max(b),
                _ => s.ranges.push((a, b)),
            }
        }
        s
    }

    pub fn ranges(&self) -> &[(u64, u64)] {
        &self.ranges
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Number of members.
    pub fn count(&self) -> u64 {
        self.ranges.iter().map(|(a, b)| b - a + 1).sum()
    }

    pub fn contains(&self, v: u64) -> bool {
        self.ranges.binary_search_by(|(a, b)| {
            if v < *a {
                std::cmp::Ordering::Greater
            } else if v > *b {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        }).is_ok()
    }

    pub fn insert(&mut self, v: u64) {
        self.insert_range(v, v);
    }

    pub fn insert_range(&mut self, lo: u64, hi: u64) {
        if lo > hi {
            return;
        }
        // Fast paths: appending in order is what a download does.
        match self.ranges.last_mut() {
            None => {
                self.ranges.push((lo, hi));
                return;
            }
            Some(last) if lo > last.1.saturating_add(1) => {
                self.ranges.push((lo, hi));
                return;
            }
            Some(last) if lo >= last.0 && lo <= last.1.saturating_add(1) => {
                last.1 = last.1.max(hi);
                return;
            }
            _ => {}
        }
        let mut all = std::mem::take(&mut self.ranges);
        all.push((lo, hi));
        *self = Self::from_ranges(all);
    }

    pub fn union(&self, other: &Idset) -> Idset {
        Self::from_ranges(self.ranges.iter().chain(other.ranges.iter()).copied())
    }

    /// Members of `self` that are not in `other`.
    pub fn subtract(&self, other: &Idset) -> Idset {
        let mut out = Vec::new();
        let mut j = 0;
        for &(a, b) in &self.ranges {
            let mut lo = a;
            let mut done = false;
            while j < other.ranges.len() && other.ranges[j].1 < lo {
                j += 1;
            }
            let mut k = j;
            while k < other.ranges.len() && other.ranges[k].0 <= b {
                let (oa, ob) = other.ranges[k];
                if oa > lo {
                    out.push((lo, oa - 1));
                }
                if ob >= b {
                    done = true;
                    break;
                }
                lo = ob + 1;
                k += 1;
            }
            if !done {
                out.push((lo, b));
            }
        }
        Idset { ranges: out }
    }

    pub fn subtract_value(&mut self, v: u64) {
        *self = self.subtract(&Idset::from_values([v]));
    }

    /// Iterates over every member (only sensible for small sets).
    pub fn values(&self) -> impl Iterator<Item = u64> + '_ {
        self.ranges.iter().flat_map(|(a, b)| *a..=*b)
    }

    // ---- GLOBSET codec -----------------------------------------------------------------------------------

    /// Serializes the set as a GLOBSET including the End command. An empty set is a single End byte.
    pub fn write_globset(&self, w: &mut Writer) {
        encode_group(&self.ranges, 0, w);
        w.u8(0x00);
    }

    pub fn globset_bytes(&self) -> Vec<u8> {
        let mut w = Writer::new();
        self.write_globset(&mut w);
        w.into_vec()
    }

    /// Parses a GLOBSET up to and including its End command.
    pub fn read_globset(r: &mut Reader<'_>) -> WireResult<Self> {
        let mut stack: Vec<u8> = Vec::with_capacity(6);
        let mut groups: Vec<usize> = Vec::new();
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        let val = |prefix: &[u8], suffix: &[u8]| -> u64 {
            let mut b = [0u8; 8];
            let all: Vec<u8> = prefix.iter().chain(suffix.iter()).copied().collect();
            b[2..2 + all.len()].copy_from_slice(&all);
            u64::from_be_bytes(b)
        };
        loop {
            let cmd = r.u8()?;
            match cmd {
                0x00 => {
                    if !stack.is_empty() {
                        return Err(WireError::Invalid("GLOBSET ends with a non-empty stack"));
                    }
                    break;
                }
                1..=6 => {
                    let n = cmd as usize;
                    if stack.len() + n > 6 {
                        return Err(WireError::Invalid("GLOBSET stack overflow"));
                    }
                    stack.extend_from_slice(r.bytes(n)?);
                    if stack.len() == 6 {
                        let v = val(&stack, &[]);
                        ranges.push((v, v));
                        stack.truncate(stack.len() - n);
                    } else {
                        groups.push(n);
                    }
                }
                0x42 => {
                    if stack.len() != 5 {
                        return Err(WireError::Invalid("GLOBSET bitmask needs five bytes on the stack"));
                    }
                    let start = r.u8()?;
                    let mask = r.u8()?;
                    let first = val(&stack, &[start]);
                    ranges.push((first, first));
                    for bit in 0..8u32 {
                        if mask & (1 << bit) != 0 {
                            let low = u32::from(start) + 1 + bit;
                            if low > 0xFF {
                                return Err(WireError::Invalid("GLOBSET bitmask overflows its low byte"));
                            }
                            let v = val(&stack, &[low as u8]);
                            ranges.push((v, v));
                        }
                    }
                }
                0x50 => {
                    let n = groups.pop().ok_or(WireError::Invalid("GLOBSET pop on an empty stack"))?;
                    stack.truncate(stack.len() - n);
                }
                0x52 => {
                    if stack.len() >= 6 {
                        return Err(WireError::Invalid("GLOBSET range without room"));
                    }
                    let n = 6 - stack.len();
                    let lo = val(&stack, r.bytes(n)?);
                    let hi = val(&stack, r.bytes(n)?);
                    if lo > hi {
                        return Err(WireError::Invalid("GLOBSET range is inverted"));
                    }
                    ranges.push((lo, hi));
                }
                _ => return Err(WireError::Invalid("unknown GLOBSET command")),
            }
        }
        Ok(Self::from_ranges(ranges))
    }
}

fn be6(v: u64) -> [u8; 6] {
    let b = v.to_be_bytes();
    [b[2], b[3], b[4], b[5], b[6], b[7]]
}

/// Encodes `ranges` (sorted, disjoint) that all share the first `depth` bytes, which are already pushed.
fn encode_group(ranges: &[(u64, u64)], depth: usize, w: &mut Writer) {
    if ranges.is_empty() {
        return;
    }
    let lows: Vec<[u8; 6]> = ranges.iter().map(|r| be6(r.0)).collect();
    let highs: Vec<[u8; 6]> = ranges.iter().map(|r| be6(r.1)).collect();
    if ranges.len() == 1 {
        let (lo, hi) = (lows[0], highs[0]);
        if lo == hi {
            // Singleton: push the rest of the value; the push undoes itself.
            w.u8((6 - depth) as u8).bytes(&lo[depth..]);
            return;
        }
        // Common prefix of the two bounds, but leave at least one byte for the range.
        let mut cp = 0;
        while depth + cp < 5 && lo[depth + cp] == hi[depth + cp] {
            cp += 1;
        }
        if cp > 0 {
            w.u8(cp as u8).bytes(&lo[depth..depth + cp]);
        }
        w.u8(0x52).bytes(&lo[depth + cp..]).bytes(&hi[depth + cp..]);
        if cp > 0 {
            w.u8(0x50);
        }
        return;
    }
    // Common prefix of every bound in the group (never reaches six bytes: the bounds differ).
    let mut cp = 0;
    while depth + cp < 5 && lows.iter().chain(highs.iter()).all(|b| b[depth + cp] == lows[0][depth + cp]) {
        cp += 1;
    }
    if cp > 0 {
        w.u8(cp as u8).bytes(&lows[0][depth..depth + cp]);
        encode_group(ranges, depth + cp, w);
        w.u8(0x50);
        return;
    }
    // A sparse group at the last byte that fits one bitmask.
    if depth == 5 {
        let first = lows[0][5];
        let last = highs[highs.len() - 1][5];
        if usize::from(last - first) <= 8 {
            let mut mask = 0u8;
            for r in ranges {
                for v in r.0..=r.1 {
                    let low = (v & 0xFF) as u8;
                    if low > first {
                        mask |= 1 << (low - first - 1);
                    }
                }
            }
            w.u8(0x42).u8(first).u8(mask);
            return;
        }
    }
    // Split by the byte at `depth` where the bounds agree on it; ranges that span several values of it are
    // written as ranges of this depth.
    let mut i = 0;
    while i < ranges.len() {
        let same = lows[i][depth] == highs[i][depth];
        if !same {
            w.u8(0x52).bytes(&lows[i][depth..]).bytes(&highs[i][depth..]);
            i += 1;
            continue;
        }
        let b = lows[i][depth];
        let mut j = i + 1;
        while j < ranges.len() && lows[j][depth] == b && highs[j][depth] == b {
            j += 1;
        }
        if j - i == 1 && lows[i] == highs[i] {
            // A singleton: push the rest of the value; the push undoes itself.
            w.u8((6 - depth) as u8).bytes(&lows[i][depth..]);
            i = j;
            continue;
        }
        w.u8(1).u8(b);
        encode_group(&ranges[i..j], depth + 1, w);
        w.u8(0x50);
        i = j;
    }
}

// ---- IDSETs --------------------------------------------------------------------------------------------------

/// REPLID-based IDSET (2.2.2.4.1): `u16 REPLID` + GLOBSET, repeated.
pub type ReplIdSets = BTreeMap<u16, Idset>;
/// REPLGUID-based IDSET (2.2.2.4.2): 16-byte REPLGUID + GLOBSET, repeated.
pub type ReplGuidSets = BTreeMap<Uuid, Idset>;

pub fn parse_replid(data: &[u8]) -> WireResult<ReplIdSets> {
    let mut r = Reader::new(data);
    let mut out = ReplIdSets::new();
    while !r.is_empty() {
        let id = r.u16()?;
        let set = Idset::read_globset(&mut r)?;
        let e = out.entry(id).or_default();
        *e = e.union(&set);
    }
    Ok(out)
}

pub fn write_replid(sets: &ReplIdSets) -> Vec<u8> {
    let mut w = Writer::new();
    for (id, set) in sets {
        w.u16(*id);
        set.write_globset(&mut w);
    }
    w.into_vec()
}

pub fn parse_replguid(data: &[u8]) -> WireResult<ReplGuidSets> {
    let mut r = Reader::new(data);
    let mut out = ReplGuidSets::new();
    while !r.is_empty() {
        let g = r.guid()?;
        let set = Idset::read_globset(&mut r)?;
        let e = out.entry(g).or_default();
        *e = e.union(&set);
    }
    Ok(out)
}

/// Sets without members are left out: a GUID with an empty GLOBSET carries no information.
pub fn write_replguid(sets: &ReplGuidSets) -> Vec<u8> {
    let mut w = Writer::new();
    for (g, set) in sets {
        if set.is_empty() {
            continue;
        }
        w.guid(g);
        set.write_globset(&mut w);
    }
    w.into_vec()
}

// ---- ICS state -----------------------------------------------------------------------------------------------

/// The four ICS state properties of a synchronization (2.2.1.1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IcsState {
    /// MetaTagIdsetGiven: ids of the objects in the client's replica.
    pub given: ReplGuidSets,
    /// MetaTagCnsetSeen.
    pub seen: ReplGuidSets,
    /// MetaTagCnsetSeenFAI.
    pub seen_fai: ReplGuidSets,
    /// MetaTagCnsetRead.
    pub read: ReplGuidSets,
}

pub const TAG_IDSET_GIVEN: u32 = 0x4017_0003;
pub const TAG_CNSET_SEEN: u32 = 0x6796_0102;
pub const TAG_CNSET_SEEN_FAI: u32 = 0x67DA_0102;
pub const TAG_CNSET_READ: u32 = 0x67D2_0102;
pub const TAG_IDSET_DELETED: u32 = 0x67E5_0102;
pub const TAG_NO_LONGER_IN_SCOPE: u32 = 0x4021_0102;
pub const TAG_EXPIRED: u32 = 0x6793_0102;
pub const TAG_IDSET_READ: u32 = 0x402D_0102;
pub const TAG_IDSET_UNREAD: u32 = 0x402E_0102;

impl IcsState {
    /// Stores one uploaded state property. Unknown properties are ignored. The Given set is accepted as
    /// Integer32 (how it is announced) or Binary.
    pub fn set_property(&mut self, tag: u32, data: &[u8]) -> WireResult<bool> {
        let id = tag >> 16;
        let sets = parse_replguid(data)?;
        match id {
            0x4017 => self.given = sets,
            0x6796 => self.seen = sets,
            0x67DA => self.seen_fai = sets,
            0x67D2 => self.read = sets,
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The state properties as (tag, serialized value), in the order of the final state of a stream.
    pub fn properties(&self, contents: bool) -> Vec<(u32, Vec<u8>)> {
        let mut v = vec![(TAG_CNSET_SEEN, write_replguid(&self.seen))];
        if contents {
            v.push((TAG_CNSET_SEEN_FAI, write_replguid(&self.seen_fai)));
        }
        v.push((TAG_IDSET_GIVEN, write_replguid(&self.given)));
        if contents {
            v.push((TAG_CNSET_READ, write_replguid(&self.read)));
        }
        v
    }
}

// ---- change keys and PCLs ------------------------------------------------------------------------------------

/// Splits a PredecessorChangeList into its XIDs (SizedXid = size byte + XID, size 17..=24).
pub fn parse_pcl(data: &[u8]) -> Option<Vec<(Uuid, Vec<u8>)>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let n = data[i] as usize;
        if !(17..=24).contains(&n) || i + 1 + n > data.len() {
            return None;
        }
        let guid = Uuid::from_slice_le(&data[i + 1..i + 17]).ok()?;
        out.push((guid, data[i + 17..i + 1 + n].to_vec()));
        i += 1 + n;
    }
    Some(out)
}

/// Splits a 17..=24 byte XID into GUID and local id bytes.
pub fn parse_xid(data: &[u8]) -> Option<(Uuid, &[u8])> {
    if !(17..=24).contains(&data.len()) {
        return None;
    }
    Some((Uuid::from_slice_le(&data[..16]).ok()?, &data[16..]))
}

/// Merges the change key `xid` into a PCL: an entry of the same GUID is replaced when the new local id is
/// larger (bytewise, big-endian), otherwise the entry is added; the result is sorted by GUID.
///
/// Outlook's OST importer requires that order: it drops a folder or message
/// whose PCL GUIDs are not strictly ascending in wire bytes (MSPST32 ImportFolderChange, SYNC_E_IGNORE),
/// silently, along with every subfolder below it.
pub fn pcl_merge(pcl: &[u8], xid: &[u8]) -> Vec<u8> {
    let mut entries = parse_pcl(pcl).unwrap_or_default();
    if let Some((g, local)) = parse_xid(xid) {
        match entries.iter_mut().find(|(eg, _)| *eg == g) {
            Some(e) => {
                if local.len() > e.1.len() || (local.len() == e.1.len() && local > &e.1[..]) {
                    e.1 = local.to_vec();
                }
            }
            None => entries.push((g, local.to_vec())),
        }
    }
    entries.sort_by_key(|e| e.0.to_bytes_le());
    let mut out = Vec::new();
    for (g, local) in entries {
        out.push((16 + local.len()) as u8);
        out.extend_from_slice(&g.to_bytes_le());
        out.extend_from_slice(&local);
    }
    out
}

/// The PCL holding the changes of both.
pub fn pcl_union(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut out = pcl_merge(a, &[]);
    for (g, local) in parse_pcl(b).unwrap_or_default() {
        let mut xid = g.to_bytes_le().to_vec();
        xid.extend_from_slice(&local);
        out = pcl_merge(&out, &xid);
    }
    out
}

/// Whether the PCL `a` already holds every change of the PCL `b`: each entry of `b` has an entry of the same GUID in
/// `a` with a counter at least as high.
pub fn pcl_covers(a: &[u8], b: &[u8]) -> bool {
    let a = parse_pcl(a).unwrap_or_default();
    parse_pcl(b).unwrap_or_default().iter().all(|(g, lb)| a.iter().any(|(ga, la)| ga == g && xid_local(la) >= xid_local(lb)))
}

/// The ChangeKey of an object: the imported one while it is current, else one made of the replica GUID and
/// the change number.
pub fn change_key_of(repl_guid: &Uuid, meta: &ex_store::IcsMeta, cn: i64) -> Vec<u8> {
    match &meta.chg_key {
        Some(k) if meta.identity_fresh() => k.clone(),
        _ => crate::pv::xid(repl_guid, cn.max(0) as u64),
    }
}

/// The PredecessorChangeList of an object: the imported one while current; after later changes the old list
/// with the new change key merged in.
pub fn pcl_of(repl_guid: &Uuid, meta: &ex_store::IcsMeta, cn: i64) -> Vec<u8> {
    let own = crate::pv::xid(repl_guid, cn.max(0) as u64);
    match (&meta.pcl, meta.identity_fresh()) {
        // A stored PCL may have been written in an older (wrong) order: write it in Exchange's order.
        (Some(p), true) => if parse_pcl(p).is_some() { pcl_merge(p, &[]) } else { p.clone() },
        (Some(p), false) => pcl_merge(p, &own),
        (None, _) => pcl_merge(&[], &own),
    }
}

/// The numeric local id of an XID's trailing bytes.
pub fn xid_local(local: &[u8]) -> u64 {
    local.iter().fold(0u64, |a, b| (a << 8) | u64::from(*b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[(u64, u64)]) -> Idset {
        Idset::from_ranges(v.iter().copied())
    }

    #[test]
    fn spec_replid_vector_decodes_and_encodes_bit_exact() {
        // MS-OXCFXICS 4.4: {1: {5-6, 0x10}, 2: {9}}.
        let wire = [0x01, 0x00, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x52, 0x05, 0x06, 0x01, 0x10, 0x50, 0x00, 0x02, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x09, 0x00];
        let m = parse_replid(&wire).unwrap();
        assert_eq!(m[&1], set(&[(5, 6), (0x10, 0x10)]));
        assert_eq!(m[&2], set(&[(9, 9)]));
        assert_eq!(write_replid(&m), wire);
    }

    #[test]
    fn pcl_entries_sort_by_wire_bytes_like_exchange() {
        // Wire 1E8841C8... sorts before 3204901E...,
        // although in RFC order (C841881E... vs 1E900432...) it would come after.
        let local = Uuid::from_bytes_le([0x1E, 0x88, 0x41, 0xC8, 0x09, 0xE1, 0x37, 0x57, 0xB6, 0xCC, 0xB9, 0x42, 0xA5, 0x1F, 0x83, 0x92]);
        let foreign = Uuid::from_bytes_le([0x32, 0x04, 0x90, 0x1E, 0x54, 0x63, 0xB5, 0x4B, 0x89, 0x15, 0xFE, 0x9F, 0xAD, 0x0B, 0x94, 0x7A]);
        let pcl = pcl_merge(&pcl_merge(&[], &crate::pv::xid(&foreign, 0x425)), &crate::pv::xid(&local, 0x2E639));
        assert_eq!(&pcl[1..5], &[0x1E, 0x88, 0x41, 0xC8]);
        let second = 1 + pcl[0] as usize;
        assert_eq!(&pcl[second + 1..second + 5], &[0x32, 0x04, 0x90, 0x1E]);
        // A PCL stored in the old order is rewritten in wire order on read.
        let mut old = Vec::new();
        for (g, n) in [(foreign, 0x425u64), (local, 0x2E639)] {
            let x = crate::pv::xid(&g, n);
            old.push(x.len() as u8);
            old.extend_from_slice(&x);
        }
        assert_eq!(pcl_merge(&old, &[]), pcl);
    }

    #[test]
    fn exchange_sample_cnset() {
        let wire = [0x03, 0x00, 0x00, 0x00, 0x52, 0x00, 0x00, 0x01, 0x78, 0x4D, 0x1D, 0x50, 0x00];
        let s = Idset::read_globset(&mut Reader::new(&wire)).unwrap();
        assert_eq!(s, set(&[(1, 0x784D1D)]));
        assert_eq!(s.globset_bytes(), wire);
    }

    #[test]
    fn exchange_sample_with_bitmask_and_two_guids() {
        // From the 4.5 example: IdsetGiven with two replicas.
        let g1 = Uuid::parse_str("0ffbd719-1606-41a1-bff6-91c763daa866").unwrap();
        let g2 = Uuid::parse_str("79670cd2-4cac-4250-892c-245d2d1ae3a4").unwrap();
        let mut wire = Vec::new();
        wire.extend_from_slice(&g1.to_bytes_le());
        wire.extend_from_slice(&[0x05, 0x00, 0x00, 0x00, 0x78, 0x2E, 0x52, 0x1D, 0x22, 0x50, 0x00]);
        wire.extend_from_slice(&g2.to_bytes_le());
        wire.extend_from_slice(&[0x05, 0x00, 0x00, 0x00, 0x78, 0x06, 0x42, 0x01, 0x01, 0x01, 0x0C, 0x50, 0x00]);
        let m = parse_replguid(&wire).unwrap();
        assert_eq!(m[&g1], set(&[(0x782E1D, 0x782E22)]));
        assert_eq!(m[&g2], set(&[(0x780601, 0x780602), (0x78060C, 0x78060C)]));
        // Our encoder writes the same sets (bitmask for the sparse low-byte group, ranges otherwise); the
        // bytes may differ from Exchange's, the meaning may not.
        assert_eq!(parse_replguid(&write_replguid(&m)).unwrap(), m);
    }

    #[test]
    fn bitmask_spec_example() {
        // {1-3, 5, 7-9} below a five byte prefix: start 0x01, mask 0xEB.
        let wire = [0x05, 0, 0, 0, 0, 0, 0x42, 0x01, 0xEB, 0x50, 0x00];
        let s = Idset::read_globset(&mut Reader::new(&wire)).unwrap();
        assert_eq!(s, set(&[(1, 3), (5, 5), (7, 9)]));
        assert_eq!(s.globset_bytes(), wire);
    }

    #[test]
    fn roundtrip_many_shapes() {
        let shapes: Vec<Vec<(u64, u64)>> = vec![
            vec![],
            vec![(1, 1)],
            vec![(0, 0)],
            vec![(0xFFFF_FFFF_FFFF, 0xFFFF_FFFF_FFFF)],
            vec![(1, 0xFFFF_FFFF_FFFF)],
            vec![(0x10_0000_0001, 0x10_0000_0010)],
            vec![(1, 2), (4, 4), (0x100, 0x2FF), (0x1_0000, 0x1_0000), (0x1_0002, 0x5_0000), (0x20_0000_0000, 0x20_0000_0007)],
            vec![(0x2000_0000_0001, 0x2000_0000_0001), (0x2000_0000_0003, 0x2000_0000_0003), (0x2000_0000_0010, 0x2000_0000_0012)],
            (0..300u64).map(|i| (i * 3, i * 3)).collect(),
            (0..40u64).map(|i| (0x1000_0000_0000 + i * 0x10000, 0x1000_0000_0000 + i * 0x10000 + 5)).collect(),
        ];
        for sh in shapes {
            let s = set(&sh);
            let b = s.globset_bytes();
            let mut r = Reader::new(&b);
            assert_eq!(Idset::read_globset(&mut r).unwrap(), s, "shape {sh:?}");
            assert!(r.is_empty());
        }
        assert_eq!(Idset::new().globset_bytes(), [0x00]);
    }

    #[test]
    fn malformed_globsets_are_rejected() {
        for bad in [&[0x07][..], &[0x01, 0x00], &[0x50, 0x00], &[0x42, 0, 0, 0x00], &[0x52, 1, 2, 3], &[0x03, 0, 0, 0, 0x00], &[0x01, 0x01, 0x52, 1, 0, 0x00]] {
            assert!(Idset::read_globset(&mut Reader::new(bad)).is_err(), "{bad:02x?}");
        }
        // Bitmask bit that overflows the low byte.
        assert!(Idset::read_globset(&mut Reader::new(&[0x05, 0, 0, 0, 0, 0, 0x42, 0xFF, 0x01, 0x50, 0x00])).is_err());
    }

    #[test]
    fn set_algebra() {
        let a = set(&[(1, 10), (20, 30)]);
        let b = set(&[(5, 22), (28, 40)]);
        assert_eq!(a.subtract(&b), set(&[(1, 4), (23, 27)]));
        assert_eq!(b.subtract(&a), set(&[(11, 19), (31, 40)]));
        assert_eq!(a.union(&b), set(&[(1, 40)]));
        assert!(a.contains(25) && !a.contains(15));
        assert_eq!(a.count(), 21);
        let mut c = Idset::new();
        for v in [5, 3, 4, 10] {
            c.insert(v);
        }
        assert_eq!(c, set(&[(3, 5), (10, 10)]));
        assert_eq!(Idset::from_values([1, 2, 3, 7]), set(&[(1, 3), (7, 7)]));
        assert!(set(&[(1, 5)]).subtract(&set(&[(1, 5)])).is_empty());
    }

    #[test]
    fn pcl_merge_replaces_same_guid_and_sorts() {
        let g1 = Uuid::parse_str("0ffbd719-1606-41a1-bff6-91c763daa866").unwrap();
        let g2 = Uuid::parse_str("75dcb0e0-edb1-481e-b5ce-ec3400896353").unwrap();
        let p = crate::pv::pcl(&g2, 7);
        let m = pcl_merge(&p, &crate::pv::xid(&g1, 3));
        let e = parse_pcl(&m).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].0, g1);
        let m = pcl_merge(&m, &crate::pv::xid(&g2, 9));
        let e = parse_pcl(&m).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!(xid_local(&e[1].1), 9);
        // A smaller change number does not replace.
        let m2 = pcl_merge(&m, &crate::pv::xid(&g2, 8));
        assert_eq!(m2, m);
        assert!(parse_pcl(&[3, 1, 2, 3]).is_none());
    }

    #[test]
    fn state_properties_roundtrip() {
        let g = Uuid::parse_str("0ffbd719-1606-41a1-bff6-91c763daa866").unwrap();
        let mut st = IcsState::default();
        st.seen.insert(g, set(&[(1, 0x784D1D)]));
        st.given.insert(g, set(&[(0x200000000001, 0x200000000005)]));
        let props = st.properties(true);
        assert_eq!(props.len(), 4);
        let mut back = IcsState::default();
        for (t, v) in &props {
            assert!(back.set_property(*t, v).unwrap());
        }
        assert_eq!(back.seen, st.seen);
        assert_eq!(back.given, st.given);
        // Given also arrives typed Binary.
        let mut b2 = IcsState::default();
        b2.set_property(0x4017_0102, &props[2].1).unwrap();
        assert_eq!(b2.given, st.given);
    }
}
