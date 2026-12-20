//! MS-CFB writer: version 3 (512-byte sectors), a mini stream for streams under 4096 bytes, DIFAT for large files.
//!
//! The output depends only on the input (timestamps are zero, entries and sectors are laid out in a fixed order), so a
//! message exports to the same bytes every time. Sibling entries form a balanced binary tree ordered as MS-CFB 2.6.4
//! requires (shorter name first, then upper-cased UTF-16 code units) and coloured so it is a valid red-black tree.
//!
//! Reference: [MS-CFB] sections 2.1 (header), 2.3 (FAT), 2.4 (mini FAT), 2.5 (DIFAT), 2.6 (directory). No Exchange or Outlook
//! binary spells the container out: Exchange hands it to the OS (`StgCreateDocfileOnILockBytes`, `ComStorage`), so the
//! specification is the only source for this file.

use crate::Error;

const SECTOR: usize = 512;
const MINI_SECTOR: usize = 64;
const MINI_CUTOFF: usize = 4096;
const FAT_PER_SECTOR: usize = SECTOR / 4;
const DIFAT_IN_HEADER: usize = 109;
const DIR_ENTRY: usize = 128;
const FREESECT: u32 = 0xFFFF_FFFF;
const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
const FATSECT: u32 = 0xFFFF_FFFD;
const DIFSECT: u32 = 0xFFFF_FFFC;
const NOSTREAM: u32 = 0xFFFF_FFFF;
const MAX_ENTRIES: usize = 1 << 20;
const MAX_DEPTH: usize = 32;
const MAX_NAME_UNITS: usize = 31;

/// An entry of a storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Storage(Storage),
    Stream(Vec<u8>),
}

/// A storage: a class id (all zero for none) and named children.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Storage {
    pub clsid: [u8; 16],
    pub children: Vec<(String, Node)>,
}

impl Storage {
    pub fn new(clsid: [u8; 16]) -> Self {
        Self { clsid, children: Vec::new() }
    }

    pub fn add_stream(&mut self, name: impl Into<String>, data: Vec<u8>) {
        self.children.push((name.into(), Node::Stream(data)));
    }

    pub fn add_storage(&mut self, name: impl Into<String>, s: Storage) {
        self.children.push((name.into(), Node::Storage(s)));
    }
}

struct Entry {
    name: Vec<u16>,
    kind: u8,
    clsid: [u8; 16],
    left: u32,
    right: u32,
    child: u32,
    red: bool,
    start: u32,
    size: u64,
}

fn units(name: &str) -> Result<Vec<u16>, Error> {
    let u: Vec<u16> = name.encode_utf16().collect();
    if u.is_empty() || u.len() > MAX_NAME_UNITS {
        return Err(Error::BadName(name.to_owned()));
    }
    Ok(u)
}

/// MS-CFB 2.6.4: shorter names first, equal lengths by upper-cased code units.
fn upper(u: &[u16]) -> Vec<u16> {
    u.iter().map(|&c| char::from_u32(u32::from(c)).map_or(c, |ch| ch.to_uppercase().next().map_or(c, |m| u16::try_from(u32::from(m)).unwrap_or(c)))).collect()
}

fn cmp_names(a: &[u16], b: &[u16]) -> std::cmp::Ordering {
    a.len().cmp(&b.len()).then_with(|| upper(a).cmp(&upper(b)))
}

/// Balanced tree over `ids[lo..hi]` (already sorted); returns the root id and fills the links and the depth of each node.
fn link(entries: &mut [Entry], ids: &[u32], depth: usize, depths: &mut Vec<(u32, usize)>) -> u32 {
    if ids.is_empty() {
        return NOSTREAM;
    }
    let mid = ids.len() / 2;
    let id = ids[mid];
    depths.push((id, depth));
    let l = link(entries, &ids[..mid], depth + 1, depths);
    let r = link(entries, &ids[mid + 1..], depth + 1, depths);
    entries[id as usize].left = l;
    entries[id as usize].right = r;
    id
}

struct Pending<'a> {
    storage: &'a Storage,
    id: u32,
}

/// Lays out the directory: root is entry 0; the children of each storage take consecutive ids.
fn build_dir<'a>(root: &'a Storage, streams: &mut Vec<&'a [u8]>) -> Result<Vec<Entry>, Error> {
    let mut entries = vec![Entry { name: "Root Entry".encode_utf16().collect(), kind: 5, clsid: root.clsid, left: NOSTREAM, right: NOSTREAM, child: NOSTREAM, red: false, start: ENDOFCHAIN, size: 0 }];
    streams.push(&[]); // entry 0: the mini stream, filled in later
    let mut queue = vec![(Pending { storage: root, id: 0 }, 0usize)];
    let mut qi = 0;
    while qi < queue.len() {
        let (p, depth) = (Pending { storage: queue[qi].0.storage, id: queue[qi].0.id }, queue[qi].1);
        qi += 1;
        if depth > MAX_DEPTH {
            return Err(Error::TooMany);
        }
        let mut kids: Vec<(Vec<u16>, &Node, &str)> = Vec::with_capacity(p.storage.children.len());
        for (name, node) in &p.storage.children {
            kids.push((units(name)?, node, name));
        }
        kids.sort_by(|a, b| cmp_names(&a.0, &b.0));
        for w in kids.windows(2) {
            if cmp_names(&w[0].0, &w[1].0).is_eq() {
                return Err(Error::BadName(w[1].2.to_owned()));
            }
        }
        if entries.len() + kids.len() > MAX_ENTRIES {
            return Err(Error::TooMany);
        }
        let mut ids = Vec::with_capacity(kids.len());
        for (name, node, _) in kids {
            let id = entries.len() as u32;
            ids.push(id);
            match node {
                Node::Stream(d) => {
                    entries.push(Entry { name, kind: 2, clsid: [0; 16], left: NOSTREAM, right: NOSTREAM, child: NOSTREAM, red: false, start: ENDOFCHAIN, size: d.len() as u64 });
                    streams.push(d);
                }
                Node::Storage(s) => {
                    entries.push(Entry { name, kind: 1, clsid: s.clsid, left: NOSTREAM, right: NOSTREAM, child: NOSTREAM, red: false, start: ENDOFCHAIN, size: 0 });
                    streams.push(&[]);
                    queue.push((Pending { storage: s, id }, depth + 1));
                }
            }
        }
        let mut depths = Vec::new();
        let top = link(&mut entries, &ids, 0, &mut depths);
        entries[p.id as usize].child = top;
        // A perfect tree is all black; otherwise the deepest level is red, which keeps the black height equal on every path.
        let max = depths.iter().map(|d| d.1).max().unwrap_or(0);
        if ids.len() + 1 != 1usize << (max + 1) {
            for (id, d) in depths {
                entries[id as usize].red = d == max;
            }
        }
    }
    Ok(entries)
}

fn put_u32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn sectors_for(len: usize, size: usize) -> usize {
    len.div_ceil(size)
}

/// The bytes of the compound file for `root`. `limit` bounds the size of the result (the sum of the stream sizes is checked
/// before anything is allocated).
pub fn write(root: &Storage, limit: usize) -> Result<Vec<u8>, Error> {
    let mut streams: Vec<&[u8]> = Vec::new();
    let mut entries = build_dir(root, &mut streams)?;
    let total: usize = streams.iter().try_fold(0usize, |a, s| a.checked_add(s.len())).ok_or(Error::TooLarge)?;
    // Padding to sectors, the directory and the FAT are small next to the data; 4 KiB per started 128 KiB bounds them generously.
    let bound = total.checked_add(total / 32).and_then(|t| t.checked_add(entries.len() * DIR_ENTRY + 8 * SECTOR + 2 * MINI_CUTOFF)).ok_or(Error::TooLarge)?;
    if bound > limit.saturating_add(limit / 16 + 64 * 1024) || total > limit {
        return Err(Error::TooLarge);
    }

    // The mini stream: every stream under the cutoff, each padded to 64 bytes.
    let mut mini: Vec<u8> = Vec::new();
    let mut mini_fat: Vec<u32> = Vec::new();
    let mut big: Vec<usize> = Vec::new();
    for (i, d) in streams.iter().enumerate().skip(1) {
        if entries[i].kind != 2 || d.is_empty() {
            continue;
        }
        if d.len() < MINI_CUTOFF {
            let n = sectors_for(d.len(), MINI_SECTOR);
            let first = mini_fat.len() as u32;
            entries[i].start = first;
            for k in 0..n {
                mini_fat.push(if k + 1 == n { ENDOFCHAIN } else { first + k as u32 + 1 });
            }
            mini.extend_from_slice(d);
            mini.resize(mini_fat.len() * MINI_SECTOR, 0);
        } else {
            big.push(i);
        }
    }
    let mini_sectors = sectors_for(mini.len(), SECTOR);
    let mini_fat_sectors = sectors_for(mini_fat.len(), FAT_PER_SECTOR);
    let dir_sectors = sectors_for(entries.len() * DIR_ENTRY, SECTOR);
    let big_sectors: usize = big.iter().map(|&i| sectors_for(streams[i].len(), SECTOR)).sum();
    let data = mini_sectors + big_sectors + mini_fat_sectors + dir_sectors;
    // The FAT has to list the data sectors, itself and the DIFAT sectors.
    let mut fat_sectors: usize = 1;
    let mut difat_sectors;
    loop {
        difat_sectors = fat_sectors.saturating_sub(DIFAT_IN_HEADER).div_ceil(FAT_PER_SECTOR - 1);
        if fat_sectors * FAT_PER_SECTOR >= data + fat_sectors + difat_sectors {
            break;
        }
        fat_sectors += 1;
    }
    let all = data + fat_sectors + difat_sectors;
    if all > (i32::MAX as usize) / SECTOR - 2 {
        return Err(Error::TooLarge);
    }

    let mut fat = vec![FREESECT; fat_sectors * FAT_PER_SECTOR];
    let mut next = 0usize;
    let mut chain = |fat: &mut Vec<u32>, n: usize| -> u32 {
        let first = next as u32;
        for k in 0..n {
            fat[next + k] = if k + 1 == n { ENDOFCHAIN } else { (next + k + 1) as u32 };
        }
        next += n;
        if n == 0 { ENDOFCHAIN } else { first }
    };
    let mini_start = chain(&mut fat, mini_sectors);
    entries[0].start = mini_start;
    entries[0].size = mini.len() as u64;
    let mut big_start = Vec::with_capacity(big.len());
    for &i in &big {
        big_start.push(chain(&mut fat, sectors_for(streams[i].len(), SECTOR)));
    }
    for (k, &i) in big.iter().enumerate() {
        entries[i].start = big_start[k];
    }
    let minifat_start = chain(&mut fat, mini_fat_sectors);
    let dir_start = chain(&mut fat, dir_sectors);
    let fat_start = next;
    for k in 0..fat_sectors {
        fat[fat_start + k] = FATSECT;
    }
    next += fat_sectors;
    let difat_start = next;
    for k in 0..difat_sectors {
        fat[difat_start + k] = DIFSECT;
    }

    let mut out: Vec<u8> = Vec::with_capacity((all + 1) * SECTOR);
    // Header (MS-CFB 2.2).
    out.extend_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(&0x003Eu16.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&0xFFFEu16.to_le_bytes());
    out.extend_from_slice(&9u16.to_le_bytes());
    out.extend_from_slice(&6u16.to_le_bytes());
    out.extend_from_slice(&[0; 6]);
    put_u32(&mut out, 0); // directory sectors: zero in version 3
    put_u32(&mut out, fat_sectors as u32);
    put_u32(&mut out, dir_start);
    put_u32(&mut out, 0);
    put_u32(&mut out, MINI_CUTOFF as u32);
    put_u32(&mut out, if mini_fat_sectors == 0 { ENDOFCHAIN } else { minifat_start });
    put_u32(&mut out, mini_fat_sectors as u32);
    put_u32(&mut out, if difat_sectors == 0 { ENDOFCHAIN } else { difat_start as u32 });
    put_u32(&mut out, difat_sectors as u32);
    for k in 0..DIFAT_IN_HEADER {
        put_u32(&mut out, if k < fat_sectors { (fat_start + k) as u32 } else { FREESECT });
    }
    debug_assert_eq!(out.len(), SECTOR);

    let pad = |out: &mut Vec<u8>| {
        let rem = out.len() % SECTOR;
        if rem != 0 {
            out.resize(out.len() + SECTOR - rem, 0);
        }
    };
    out.extend_from_slice(&mini);
    pad(&mut out);
    for &i in &big {
        out.extend_from_slice(streams[i]);
        pad(&mut out);
    }
    for k in 0..mini_fat_sectors * FAT_PER_SECTOR {
        put_u32(&mut out, mini_fat.get(k).copied().unwrap_or(FREESECT));
    }
    for (i, e) in entries.iter().enumerate() {
        let mut name = Vec::with_capacity(64);
        for u in &e.name {
            name.extend_from_slice(&u.to_le_bytes());
        }
        let name_len = name.len() + 2;
        name.resize(64, 0);
        out.extend_from_slice(&name);
        out.extend_from_slice(&(name_len as u16).to_le_bytes());
        out.push(e.kind);
        out.push(if e.red { 0 } else { 1 });
        put_u32(&mut out, e.left);
        put_u32(&mut out, e.right);
        put_u32(&mut out, e.child);
        out.extend_from_slice(&e.clsid);
        put_u32(&mut out, 0); // state bits
        out.extend_from_slice(&[0; 16]); // creation and modification times
        put_u32(&mut out, if e.kind == 1 { 0 } else { e.start });
        out.extend_from_slice(&e.size.to_le_bytes());
        debug_assert!(i < entries.len());
    }
    out.resize(out.len() + dir_sectors * SECTOR - entries.len() * DIR_ENTRY, 0);
    // Unused directory entries: type 0 with no siblings (MS-CFB 2.6.3).
    let used = entries.len();
    for k in used..dir_sectors * (SECTOR / DIR_ENTRY) {
        let at = out.len() - (dir_sectors * SECTOR - used * DIR_ENTRY) + (k - used) * DIR_ENTRY;
        out[at + 68..at + 76].copy_from_slice(&[0xFF; 8]);
        out[at + 76..at + 80].copy_from_slice(&[0xFF; 4]);
    }
    for v in &fat {
        put_u32(&mut out, *v);
    }
    // DIFAT sectors: 127 FAT sector numbers and the next DIFAT sector.
    for d in 0..difat_sectors {
        for k in 0..FAT_PER_SECTOR - 1 {
            let idx = DIFAT_IN_HEADER + d * (FAT_PER_SECTOR - 1) + k;
            put_u32(&mut out, if idx < fat_sectors { (fat_start + idx) as u32 } else { FREESECT });
        }
        put_u32(&mut out, if d + 1 < difat_sectors { (difat_start + d + 1) as u32 } else { ENDOFCHAIN });
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod reader {
    //! A small reader to check what the writer produced: it follows the header, DIFAT, FAT, mini FAT and the directory the
    //! way the specification describes, and verifies the directory tree.
    use std::collections::BTreeMap;

    pub struct File {
        pub streams: BTreeMap<String, Vec<u8>>,
        pub clsids: BTreeMap<String, [u8; 16]>,
    }

    fn u32at(b: &[u8], o: usize) -> u32 {
        u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
    }

    pub fn read(b: &[u8]) -> Result<File, String> {
        if b.len() < 512 || b[..8] != [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] || !(b.len() - 512).is_multiple_of(512) {
            return Err("header".into());
        }
        let sector = |n: u32| -> Result<&[u8], String> {
            let o = 512 + n as usize * 512;
            b.get(o..o + 512).ok_or(format!("sector {n} out of file"))
        };
        let n_fat = u32at(b, 44) as usize;
        let dir_start = u32at(b, 48);
        let mini_start = u32at(b, 60);
        let difat_start = u32at(b, 68);
        let n_difat = u32at(b, 72) as usize;
        let mut fat_secs: Vec<u32> = (0..109).map(|k| u32at(b, 76 + 4 * k)).filter(|&s| s != 0xFFFF_FFFF).collect();
        let mut d = difat_start;
        for _ in 0..n_difat {
            let s = sector(d)?;
            for k in 0..127 {
                let v = u32at(s, 4 * k);
                if v != 0xFFFF_FFFF {
                    fat_secs.push(v);
                }
            }
            d = u32at(s, 508);
        }
        if fat_secs.len() != n_fat {
            return Err(format!("fat sectors {} != {}", fat_secs.len(), n_fat));
        }
        let mut fat = Vec::new();
        for s in &fat_secs {
            let sec = sector(*s)?;
            for k in 0..128 {
                fat.push(u32at(sec, 4 * k));
            }
        }
        let chain = |start: u32| -> Result<Vec<u8>, String> {
            let mut v = Vec::new();
            let mut s = start;
            let mut n = 0;
            while s != 0xFFFF_FFFE {
                v.extend_from_slice(sector(s)?);
                s = *fat.get(s as usize).ok_or("fat range")?;
                n += 1;
                if n > fat.len() {
                    return Err("fat loop".into());
                }
            }
            Ok(v)
        };
        let dir = chain(dir_start)?;
        let mini_fat_bytes = chain(mini_start)?;
        let mini_fat: Vec<u32> = mini_fat_bytes.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
        struct E {
            name: String,
            kind: u8,
            red: bool,
            l: u32,
            r: u32,
            c: u32,
            clsid: [u8; 16],
            start: u32,
            size: u64,
        }
        let mut es = Vec::new();
        for c in dir.chunks(128) {
            let len = u16::from_le_bytes([c[64], c[65]]) as usize;
            let name = if len >= 2 { String::from_utf16(&c[..len - 2].chunks(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect::<Vec<_>>()).map_err(|e| e.to_string())? } else { String::new() };
            es.push(E { name, kind: c[66], red: c[67] == 0, l: u32at(c, 68), r: u32at(c, 72), c: u32at(c, 76), clsid: c[80..96].try_into().unwrap(), start: u32at(c, 116), size: u64::from_le_bytes(c[120..128].try_into().unwrap()) });
        }
        if es[0].kind != 5 {
            return Err("root".into());
        }
        let ministream = {
            let mut v = chain(es[0].start)?;
            v.truncate(es[0].size as usize);
            v
        };
        let mut out = File { streams: BTreeMap::new(), clsids: BTreeMap::new() };
        // Walks the sibling tree of storage `id`: ordered, and red-black (no red child of a red node, equal black height).
        fn walk(es: &[E], root: u32, prefix: &str, visit: &mut dyn FnMut(&str, &E, usize)) -> Result<(), String> {
            fn bh(es: &[E], n: u32, parent_red: bool, lo: Option<&E>, hi: Option<&E>, acc: &mut Vec<u32>) -> Result<u32, String> {
                if n == 0xFFFF_FFFF {
                    return Ok(1);
                }
                let e = &es[n as usize];
                let cmp = |a: &str, b: &str| {
                    let (a, b): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
                    super::cmp_names(&a, &b)
                };
                if let Some(l) = lo && !cmp(&l.name, &e.name).is_lt() {
                    return Err("order".into());
                }
                if let Some(h) = hi && !cmp(&e.name, &h.name).is_lt() {
                    return Err("order".into());
                }
                if parent_red && e.red {
                    return Err("red-red".into());
                }
                acc.push(n);
                let a = bh(es, e.l, e.red, lo, Some(e), acc)?;
                let b = bh(es, e.r, e.red, Some(e), hi, acc)?;
                if a != b {
                    return Err("black height".into());
                }
                Ok(a + u32::from(!e.red))
            }
            let mut acc = Vec::new();
            if root != 0xFFFF_FFFF && es[root as usize].red {
                return Err("red root".into());
            }
            bh(es, root, false, None, None, &mut acc)?;
            for n in acc {
                let e = &es[n as usize];
                let path = format!("{prefix}{}", e.name);
                visit(&path, e, n as usize);
                if e.kind == 1 {
                    walk(es, e.c, &format!("{path}/"), visit)?;
                }
            }
            Ok(())
        }
        let mut found: Vec<(String, usize)> = Vec::new();
        walk(&es, es[0].c, "", &mut |p, _, i| found.push((p.to_owned(), i)))?;
        for (path, i) in found {
            let e = &es[i];
            out.clsids.insert(path.clone(), e.clsid);
            if e.kind == 2 {
                let data = if e.size < 4096 {
                    let mut v = Vec::new();
                    let mut s = e.start;
                    while s != 0xFFFF_FFFE {
                        let o = s as usize * 64;
                        v.extend_from_slice(ministream.get(o..o + 64).ok_or("mini range")?);
                        s = *mini_fat.get(s as usize).ok_or("minifat range")?;
                        if v.len() > ministream.len() + 64 {
                            return Err("mini loop".into());
                        }
                    }
                    v.truncate(e.size as usize);
                    v
                } else {
                    let mut v = chain(e.start)?;
                    v.truncate(e.size as usize);
                    v
                };
                out.streams.insert(path, data);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(n: usize, seed: u8) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    #[test]
    fn empty_file_is_one_header_and_a_directory() {
        let out = write(&Storage::default(), 1 << 20).unwrap();
        assert_eq!(&out[..8], &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        assert!(reader::read(&out).unwrap().streams.is_empty());
        assert_eq!(out.len(), 512 * 3); // header, directory, FAT
    }

    #[test]
    fn small_and_big_streams_round_trip() {
        let mut root = Storage::default();
        let sizes = [0usize, 1, 63, 64, 65, 511, 512, 4095, 4096, 4097, 10_000, 70_000];
        for (i, n) in sizes.iter().enumerate() {
            root.add_stream(format!("s{i:02}"), pattern(*n, i as u8));
        }
        let mut sub = Storage::new([7; 16]);
        sub.add_stream("inner", pattern(5000, 9));
        sub.add_stream("tiny", vec![1, 2, 3]);
        root.add_storage("sub", sub);
        let out = write(&root, 1 << 22).unwrap();
        let f = reader::read(&out).unwrap();
        for (i, n) in sizes.iter().enumerate() {
            assert_eq!(f.streams[&format!("s{i:02}")], pattern(*n, i as u8), "size {n}");
        }
        assert_eq!(f.streams["sub/inner"], pattern(5000, 9));
        assert_eq!(f.streams["sub/tiny"], vec![1, 2, 3]);
        assert_eq!(f.clsids["sub"], [7; 16]);
    }

    #[test]
    fn output_is_deterministic() {
        let mut root = Storage::default();
        for i in 0..20 {
            root.add_stream(format!("x{i}"), pattern(100 * i, i as u8));
        }
        assert_eq!(write(&root, 1 << 20).unwrap(), write(&root, 1 << 20).unwrap());
    }

    #[test]
    fn many_siblings_form_a_valid_tree() {
        for n in [1usize, 2, 3, 4, 5, 6, 7, 8, 9, 15, 16, 17, 100] {
            let mut root = Storage::default();
            for i in 0..n {
                // Mixed lengths and case exercise the ordering rule.
                root.add_stream(if i % 2 == 0 { format!("__substg1.0_{i:08X}") } else { format!("a{i}b") }, vec![i as u8]);
            }
            let f = reader::read(&write(&root, 1 << 20).unwrap()).unwrap();
            assert_eq!(f.streams.len(), n, "{n} siblings");
        }
    }

    #[test]
    fn large_file_needs_a_difat() {
        // More than 109 FAT sectors: 109 * 128 sectors of 512 bytes = about 7 MiB.
        let mut root = Storage::default();
        root.add_stream("big", pattern(8 * 1024 * 1024, 3));
        root.add_stream("small", pattern(100, 4));
        let out = write(&root, 64 << 20).unwrap();
        assert!(u32::from_le_bytes(out[72..76].try_into().unwrap()) >= 1, "DIFAT sectors in use");
        let f = reader::read(&out).unwrap();
        assert_eq!(f.streams["big"], pattern(8 * 1024 * 1024, 3));
        assert_eq!(f.streams["small"], pattern(100, 4));
    }

    #[test]
    fn limits_and_names_are_enforced() {
        let mut root = Storage::default();
        root.add_stream("big", vec![0; 100_000]);
        assert_eq!(write(&root, 50_000), Err(Error::TooLarge));
        let mut dup = Storage::default();
        dup.add_stream("a", vec![]);
        dup.add_stream("A", vec![]);
        assert!(matches!(write(&dup, 1 << 20), Err(Error::BadName(_))));
        let mut long = Storage::default();
        long.add_stream("x".repeat(32), vec![]);
        assert!(matches!(write(&long, 1 << 20), Err(Error::BadName(_))));
        let mut deep = Storage::default();
        for _ in 0..40 {
            let mut s = Storage::default();
            std::mem::swap(&mut s, &mut deep);
            deep.add_storage("d", s);
        }
        assert_eq!(write(&deep, 1 << 20), Err(Error::TooMany));
    }
}
