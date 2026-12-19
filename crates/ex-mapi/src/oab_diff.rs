//! The incremental offline address book: the differential patch file ("binpatch", [MS-OXOAB] 2.9).
//!
//!
//! ```text
//! file header   u32 version 3, u32 min version 2, u32 block size, u32 old size, u32 new size, u32 old CRC, u32 new CRC
//! patch block   u32 patch size, u32 new size, u32 old size, u32 CRC of the new data, then the patch
//! ```
//!
//! The patch is an LZX DELTA stream: LZX whose window starts with the old data, so matches may point into it. The
//! stream is framed like the compressed full file: every 32 KiB of output has a frame led by its 16 bit length. The
//! window is `FUN_180001d84` of mspatchLInterop: the smallest power of two (at least 128 KiB) holding the old data
//! rounded up to 32 KiB plus the new data. The lab's own file (analysis/live, `*-binpatch-2.lzx`) decodes with the
//! reader in this crate's tests.
//!
//! Differences from the LZX encoder here is its own (greedy hash chain matcher, one verbatim block per
//! frame, no aligned blocks), so the bytes of a patch differ from Exchange's, the decoded result is the same.

use crate::oab::{CRC_SEED, oab_crc};

pub const MAX_BLOCK: usize = 262_144;
const FRAME: usize = 32_768;
const MIN_MATCH: usize = 2;
const MAX_MATCH: usize = 257;
/// Longest match this encoder emits: the length extensions up to `10` + 10 bits.
const MAX_LEN: usize = MAX_MATCH + 0x100 + 1023;

/// OABFilePropTags: PidTagAddressBookObjectGuid, the key the records are ordered by.
const OBJECT_GUID: u32 = 0x8C6D_0102;

// ------------------------------------------------------------------------------------------ LZX tables

const fn position_tables() -> ([u8; 52], [u32; 52]) {
    let mut eb = [0u8; 52];
    let mut base = [0u32; 52];
    let mut j = 0u8;
    let mut i = 0;
    while i < 52 {
        eb[i] = j;
        eb[i + 1] = j;
        if i != 0 && j < 17 {
            j += 1;
        }
        i += 2;
    }
    let mut acc = 0u32;
    let mut i = 0;
    while i < 52 {
        base[i] = acc;
        acc += 1 << eb[i];
        i += 1;
    }
    (eb, base)
}
static POSITION: ([u8; 52], [u32; 52]) = position_tables();

/// The window of the patch (mspatchLInterop FUN_180001d84 with the flags the interop passes).
fn window_size(old: usize, new: usize) -> usize {
    let u = old.div_ceil(0x8000) * 0x8000 + new;
    if u <= 0x20000 {
        return 0x20000;
    }
    u.next_power_of_two()
}

/// Position slots of a window ([MS-PATCH]/LZX: 2^15 .. 2^21).
fn position_slots(window: usize) -> usize {
    match window.trailing_zeros() {
        0..=15 => 30,
        16 => 32,
        17 => 34,
        18 => 36,
        19 => 38,
        20 => 42,
        _ => 50,
    }
}

// ------------------------------------------------------------------------------------------ Huffman

/// Code lengths of at most `max` bits for the frequencies; a single used symbol gets a second one so the code stays
/// complete, no used symbol leaves every length zero.
fn huffman_lengths(freq: &[u32], max: u8) -> Vec<u8> {
    let mut lens = vec![0u8; freq.len()];
    let used: Vec<usize> = (0..freq.len()).filter(|i| freq[*i] > 0).collect();
    match used.len() {
        0 => return lens,
        1 => {
            lens[used[0]] = 1;
            lens[if used[0] == 0 { 1 } else { 0 }] = 1;
            return lens;
        }
        _ => {}
    }
    let mut f: Vec<u64> = used.iter().map(|i| u64::from(freq[*i])).collect();
    loop {
        // Classic Huffman with a node array: (weight, left, right); leaves are 0..n.
        let n = f.len();
        let mut weight: Vec<u64> = f.clone();
        let mut parent: Vec<usize> = vec![usize::MAX; n];
        let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(u64, usize)>> = (0..n).map(|i| std::cmp::Reverse((f[i], i))).collect();
        while heap.len() > 1 {
            let std::cmp::Reverse((w1, a)) = heap.pop().unwrap_or(std::cmp::Reverse((0, 0)));
            let std::cmp::Reverse((w2, b)) = heap.pop().unwrap_or(std::cmp::Reverse((0, 0)));
            let id = weight.len();
            weight.push(w1 + w2);
            parent.push(usize::MAX);
            parent[a] = id;
            parent[b] = id;
            heap.push(std::cmp::Reverse((w1 + w2, id)));
        }
        let mut depth = vec![0u32; parent.len()];
        let mut worst = 0;
        for i in (0..parent.len()).rev() {
            if parent[i] != usize::MAX {
                depth[i] = depth[parent[i]] + 1;
            }
            if i < n {
                worst = worst.max(depth[i]);
            }
        }
        if worst <= u32::from(max) {
            for (k, i) in used.iter().enumerate() {
                lens[*i] = depth[k] as u8;
            }
            return lens;
        }
        // Too deep: flatten the weights and build again.
        for w in &mut f {
            *w = (*w).div_ceil(2).max(1);
        }
    }
}

/// Canonical codes (LZX order: shorter first, then by symbol).
fn canonical_codes(lens: &[u8]) -> Vec<u32> {
    let mut codes = vec![0u32; lens.len()];
    let mut code = 0u32;
    let max = lens.iter().copied().max().unwrap_or(0);
    for l in 1..=max {
        for (i, x) in lens.iter().enumerate() {
            if *x == l {
                codes[i] = code;
                code += 1;
            }
        }
        code <<= 1;
    }
    codes
}

// ------------------------------------------------------------------------------------------ bit writer

/// 16 bit little endian words, most significant bit first.
#[derive(Default)]
struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter {
    fn put(&mut self, v: u32, bits: u32) {
        debug_assert!(bits <= 24 && u64::from(v) < (1u64 << bits));
        self.acc = (self.acc << bits) | u64::from(v);
        self.n += bits;
        while self.n >= 16 {
            let w = (self.acc >> (self.n - 16)) as u16;
            self.out.extend_from_slice(&w.to_le_bytes());
            self.n -= 16;
            self.acc &= (1u64 << self.n) - 1;
        }
    }
    /// Pads to the next word (the end of a frame).
    fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 16 - self.n);
        }
    }
}

// ------------------------------------------------------------------------------------------ tree transmission

/// Pretree symbol of a run, with its extra bits `(value, bits)`.
struct PreSym {
    sym: usize,
    extra: Option<(u32, u32)>,
    /// For symbol 19 the delta symbol that follows.
    then: Option<usize>,
}

/// Run length coding of `lens[first..last]` against the previous block's lengths (LZX: ReadLengths).
fn encode_lengths(lens: &[u8], prev: &[u8], first: usize, last: usize) -> Vec<PreSym> {
    let mut out = Vec::new();
    let mut x = first;
    let delta = |x: usize| ((i32::from(prev[x]) - i32::from(lens[x]) + 17) % 17) as usize;
    while x < last {
        let mut run = 1;
        while x + run < last && lens[x + run] == lens[x] {
            run += 1;
        }
        if lens[x] == 0 && run >= 4 {
            let r = run.min(51);
            if r >= 20 {
                out.push(PreSym { sym: 18, extra: Some(((r - 20) as u32, 5)), then: None });
            } else {
                out.push(PreSym { sym: 17, extra: Some(((r - 4) as u32, 4)), then: None });
            }
            x += r;
        } else if lens[x] != 0 && run >= 4 {
            let r = run.min(5);
            out.push(PreSym { sym: 19, extra: Some(((r - 4) as u32, 1)), then: Some(delta(x)) });
            x += r;
        } else {
            out.push(PreSym { sym: delta(x), extra: None, then: None });
            x += 1;
        }
    }
    out
}

fn write_lengths(w: &mut BitWriter, lens: &[u8], prev: &[u8], first: usize, last: usize) {
    let syms = encode_lengths(lens, prev, first, last);
    let mut freq = [0u32; 20];
    for s in &syms {
        freq[s.sym] += 1;
        if let Some(t) = s.then {
            freq[t] += 1;
        }
    }
    let pl = huffman_lengths(&freq, 7);
    let pc = canonical_codes(&pl);
    for l in &pl {
        w.put(u32::from(*l), 4);
    }
    for s in &syms {
        w.put(pc[s.sym], u32::from(pl[s.sym]));
        if let Some((v, b)) = s.extra {
            w.put(v, b);
        }
        if let Some(t) = s.then {
            w.put(pc[t], u32::from(pl[t]));
        }
    }
}

// ------------------------------------------------------------------------------------------ matcher

enum Token {
    Lit(u8),
    /// Main symbol, length footer, offset extra bits, length extension.
    Match { main: usize, footer: Option<usize>, extra: (u32, u32), ext: Option<(u32, u32, u32)> },
}

struct Matcher<'a> {
    buf: &'a [u8],
    head: Vec<i32>,
    prev: Vec<i32>,
    inserted: usize,
}

const HASH_BITS: u32 = 16;

impl<'a> Matcher<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Matcher { buf, head: vec![-1; 1 << HASH_BITS], prev: vec![-1; buf.len()], inserted: 0 }
    }
    fn hash(&self, p: usize) -> usize {
        let b = &self.buf[p..p + 3];
        ((u32::from(b[0]) << 8 ^ u32::from(b[1]) << 4 ^ u32::from(b[2])).wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
    }
    /// Makes every position below `upto` findable.
    fn insert_to(&mut self, upto: usize) {
        while self.inserted < upto {
            let p = self.inserted;
            if p + 3 <= self.buf.len() {
                let h = self.hash(p);
                self.prev[p] = self.head[h];
                self.head[h] = p as i32;
            }
            self.inserted += 1;
        }
    }
    fn match_len(&self, cand: usize, p: usize, max: usize) -> usize {
        let mut l = 0;
        while l < max && self.buf[cand + l] == self.buf[p + l] {
            l += 1;
        }
        l
    }
    /// The best earlier match for position `p` of at most `max` bytes: `(length, distance)`.
    fn find(&self, p: usize, max: usize, reps: &[u32; 3]) -> Option<(usize, u32)> {
        if max < MIN_MATCH {
            return None;
        }
        let mut best: Option<(usize, u32)> = None;
        for d in reps {
            let d = *d as usize;
            if d <= p && d > 0 {
                let l = self.match_len(p - d, p, max);
                if l >= MIN_MATCH && best.is_none_or(|(bl, _)| l > bl) {
                    best = Some((l, d as u32));
                }
            }
        }
        if max >= 3 && p + 3 <= self.buf.len() {
            let mut cand = self.head[self.hash(p)];
            let mut steps = 0;
            while cand >= 0 && steps < 48 {
                let c = cand as usize;
                if c < p {
                    let l = self.match_len(c, p, max);
                    let d = (p - c) as u32;
                    // A short match far away costs more than its literals.
                    let worth = l >= 4 || d < 2048;
                    if l >= 3 && worth && best.is_none_or(|(bl, _)| l > bl) {
                        best = Some((l, d));
                    }
                }
                cand = self.prev[c];
                steps += 1;
            }
        }
        best
    }
}

/// The tokens of one frame, updating the repeated offsets.
fn tokenize(m: &mut Matcher, start: usize, end: usize, reps: &mut [u32; 3], slots: usize) -> Vec<Token> {
    let (eb, base) = &POSITION;
    let mut toks = Vec::new();
    let mut p = start;
    while p < end {
        m.insert_to(p);
        let found = m.find(p, (end - p).min(MAX_LEN), reps);
        match found {
            None => {
                toks.push(Token::Lit(m.buf[p]));
                p += 1;
            }
            Some((len, d)) => {
                let (slot, extra) = if d == reps[0] {
                    (0, (0, 0))
                } else if d == reps[1] {
                    reps.swap(0, 1);
                    (1, (0, 0))
                } else if d == reps[2] {
                    reps.swap(0, 2);
                    (2, (0, 0))
                } else {
                    let formatted = d + 2;
                    let mut s = 3;
                    while s + 1 < slots && base[s + 1] <= formatted {
                        s += 1;
                    }
                    *reps = [d, reps[0], reps[1]];
                    (s, (formatted - base[s], u32::from(eb[s])))
                };
                let l2 = len - MIN_MATCH;
                let header = l2.min(7);
                let footer = (l2 >= 7).then(|| (l2 - 7).min(248));
                let ext = (len > MAX_MATCH).then(|| {
                    let e = (len - MAX_MATCH) as u32;
                    if e < 0x100 { (0, 8, e) } else { (0b10, 10, e - 0x100) }
                });
                toks.push(Token::Match { main: 256 + slot * 8 + header, footer, extra, ext });
                p += len;
            }
        }
    }
    toks
}

// ------------------------------------------------------------------------------------------ LZX DELTA encoder

/// The LZX DELTA patch turning `old` into `new`, in frames of 32 KiB each led by its 16 bit length.
pub fn lzx_delta_encode(old: &[u8], new: &[u8]) -> Vec<u8> {
    let window = window_size(old.len(), new.len());
    let slots = position_slots(window);
    let mut buf = Vec::with_capacity(old.len() + new.len());
    buf.extend_from_slice(old);
    buf.extend_from_slice(new);
    let mut m = Matcher::new(&buf);
    let mut reps = [1u32, 1, 1];
    let mut prev_main = vec![0u8; 256 + slots * 8];
    let mut prev_len = vec![0u8; 249];
    let mut out = Vec::new();
    let mut first = true;
    let mut pos = old.len();
    let end = buf.len();
    while pos < end {
        let fend = (pos + FRAME).min(end);
        let toks = tokenize(&mut m, pos, fend, &mut reps, slots);
        let mut mf = vec![0u32; 256 + slots * 8];
        let mut lf = vec![0u32; 249];
        for t in &toks {
            match t {
                Token::Lit(b) => mf[usize::from(*b)] += 1,
                Token::Match { main, footer, .. } => {
                    mf[*main] += 1;
                    if let Some(f) = footer {
                        lf[*f] += 1;
                    }
                }
            }
        }
        let main_lens = huffman_lengths(&mf, 15);
        let len_lens = huffman_lengths(&lf, 15);
        let (mc, lc) = (canonical_codes(&main_lens), canonical_codes(&len_lens));
        let mut w = BitWriter::default();
        if first {
            w.put(0, 1); // no E8 translation
            first = false;
        }
        w.put(1, 3); // verbatim block
        w.put((fend - pos) as u32, 24);
        write_lengths(&mut w, &main_lens, &prev_main, 0, 256);
        write_lengths(&mut w, &main_lens, &prev_main, 256, 256 + slots * 8);
        write_lengths(&mut w, &len_lens, &prev_len, 0, 249);
        for t in &toks {
            match t {
                Token::Lit(b) => w.put(mc[usize::from(*b)], u32::from(main_lens[usize::from(*b)])),
                Token::Match { main, footer, extra, ext } => {
                    w.put(mc[*main], u32::from(main_lens[*main]));
                    if let Some(f) = footer {
                        w.put(lc[*f], u32::from(len_lens[*f]));
                    }
                    if extra.1 > 0 {
                        w.put(extra.0, extra.1);
                    }
                    // Exchange's LZX DELTA: the length extension follows the offset bits.
                    if let Some((prefix, bits, v)) = ext {
                        if *bits == 8 {
                            w.put(0, 1);
                        } else {
                            w.put(*prefix, 2);
                        }
                        w.put(*v, *bits);
                    }
                }
            }
        }
        w.align();
        out.extend_from_slice(&(w.out.len() as u16).to_le_bytes());
        out.extend_from_slice(&w.out);
        prev_main = main_lens;
        prev_len = len_lens;
        pos = fend;
    }
    out
}

// ------------------------------------------------------------------------------------------ the diff generator

/// .NET `Guid.CompareTo` on the bytes `new Guid(byte[])` was given.
fn guid_key(b: &[u8]) -> (u32, u16, u16, [u8; 8]) {
    let mut d = [0u8; 8];
    d.copy_from_slice(&b[8..16]);
    (u32::from_le_bytes([b[0], b[1], b[2], b[3]]), u16::from_le_bytes([b[4], b[5]]), u16::from_le_bytes([b[6], b[7]]), d)
}

fn v4_int(r: &[u8], p: &mut usize) -> Option<usize> {
    let b = *r.get(*p)?;
    let n = match b {
        0x80 => return Some(0),
        0x81..=0x84 => usize::from(b - 0x80),
        _ if b & 0x80 == 0 => {
            *p += 1;
            return Some(usize::from(b));
        }
        _ => return Some(0),
    };
    *p += 1;
    let mut v = 0usize;
    for i in 0..n {
        v |= usize::from(*r.get(*p)?) << (8 * i);
        *p += 1;
    }
    Some(v)
}

fn skip_property(tag: u32, r: &[u8], p: &mut usize) -> Option<()> {
    let ty = (tag & 0xFFFF) as u16;
    let mut n = if ty & 0x1000 != 0 { v4_int(r, p)? } else { 1 };
    while n > 0 {
        match ty & !0x1000 {
            0x0003 | 0x000B => {
                v4_int(r, p)?;
            }
            0x001E | 0x001F => {
                while *r.get(*p)? != 0 {
                    *p += 1;
                }
                *p += 1;
            }
            _ => {
                let l = v4_int(r, p)?;
                *p = p.checked_add(l)?;
            }
        }
        n -= 1;
    }
    Some(())
}

/// The object GUID of a detail record.
fn record_guid(rec: &[u8], descriptors: &[u8], hdr_count: usize, detail_count: usize) -> Option<[u8; 16]> {
    let base = 12 + hdr_count * 8;
    let tag_at = |i: usize| -> Option<u32> { Some(u32::from_le_bytes(descriptors.get(base + i * 8..base + i * 8 + 4)?.try_into().ok()?)) };
    let idx = (0..detail_count).find(|i| tag_at(*i) == Some(OBJECT_GUID))?;
    if rec.get(4 + idx / 8)? & (0x80 >> (idx % 8)) == 0 {
        return None;
    }
    let mut p = 4 + detail_count.div_ceil(8);
    for j in 0..idx {
        if rec.get(4 + j / 8)? & (0x80 >> (j % 8)) != 0 {
            skip_property(tag_at(j)?, rec, &mut p)?;
        }
    }
    let l = v4_int(rec, &mut p)?;
    (l == 16).then_some(())?;
    rec.get(p..p + 16)?.try_into().ok()
}

/// One file being walked.
struct Side<'a> {
    data: &'a [u8],
    pos: usize,
    count: u32,
    rec: &'a [u8],
    rec_remaining: usize,
    guid: Option<[u8; 16]>,
    descriptors: &'a [u8],
    hdr_count: usize,
    detail_count: usize,
    /// The buffer being filled for the next patch block (starts with the 12 byte file header).
    buf: Vec<u8>,
}

impl<'a> Side<'a> {
    fn new(data: &'a [u8]) -> Option<Self> {
        (data.len() >= 12).then_some(())?;
        Some(Side {
            data,
            pos: 12,
            count: 0,
            rec: &[],
            rec_remaining: 0,
            guid: None,
            descriptors: &[],
            hdr_count: 0,
            detail_count: 0,
            buf: data[..12].to_vec(),
        })
    }
    fn file_remaining(&self) -> usize {
        self.data.len() - self.pos
    }
    fn read_next(&mut self) -> Option<()> {
        let size = u32::from_le_bytes(self.data.get(self.pos..self.pos + 4)?.try_into().ok()?) as usize;
        (size >= 4).then_some(())?;
        let rec = self.data.get(self.pos..self.pos + size)?;
        self.pos += size;
        self.rec = rec;
        self.rec_remaining = size;
        self.count += 1;
        match self.count {
            1 => {
                self.descriptors = rec;
                self.hdr_count = u32::from_le_bytes(rec.get(4..8)?.try_into().ok()?) as usize;
                let o = 8usize.checked_add(self.hdr_count.checked_mul(8)?)?;
                self.detail_count = u32::from_le_bytes(rec.get(o..o + 4)?.try_into().ok()?) as usize;
                self.guid = Some([0; 16]);
            }
            2 => self.guid = Some([0; 16]),
            _ => self.guid = Some(record_guid(rec, self.descriptors, self.hdr_count, self.detail_count)?),
        }
        Some(())
    }
    fn consume(&mut self) -> bool {
        let take = self.rec_remaining.min(MAX_BLOCK - self.buf.len());
        self.buf.extend_from_slice(&self.rec[self.rec.len() - self.rec_remaining..][..take]);
        self.rec_remaining -= take;
        if self.rec_remaining == 0 {
            self.guid = None;
        }
        self.buf.len() == MAX_BLOCK
    }
}

/// The OabName of the header record; the first property of the header record.
fn header_name(s: &Side) -> Option<Vec<u8>> {
    // The header record lists OabName first; GetPropertyOffset skips nothing before it.
    let tags_at = 8usize;
    let mut idx = None;
    for i in 0..s.hdr_count {
        let o = tags_at + i * 8;
        if u32::from_le_bytes(s.descriptors.get(o..o + 4)?.try_into().ok()?) == 0x6800_001F {
            idx = Some(i);
        }
    }
    let idx = idx?;
    let r = s.rec;
    (r.get(4 + idx / 8)? & (0x80 >> (idx % 8)) != 0).then_some(())?;
    let mut p = 4 + s.hdr_count.div_ceil(8);
    for j in 0..idx {
        if r.get(4 + j / 8)? & (0x80 >> (j % 8)) != 0 {
            let o = tags_at + j * 8;
            skip_property(u32::from_le_bytes(s.descriptors.get(o..o + 4)?.try_into().ok()?), r, &mut p)?;
        }
    }
    let start = p;
    while *r.get(p)? != 0 {
        p += 1;
    }
    Some(r[start..p].to_vec())
}

fn write_patch_block(out: &mut Vec<u8>, old: &[u8], new: &[u8]) -> Option<()> {
    // A patch that does not fit the patch buffer is made again for the halves.
    let one = |out: &mut Vec<u8>, old: &[u8], new: &[u8]| -> Option<()> {
        let patch = lzx_delta_encode(old, new);
        (patch.len() <= MAX_BLOCK).then_some(())?;
        out.extend_from_slice(&(patch.len() as u32).to_le_bytes());
        out.extend_from_slice(&(new.len() as u32).to_le_bytes());
        out.extend_from_slice(&(old.len() as u32).to_le_bytes());
        out.extend_from_slice(&oab_crc(CRC_SEED, new).to_le_bytes());
        out.extend_from_slice(&patch);
        Some(())
    };
    if one(out, old, new).is_some() {
        return Some(());
    }
    let (ho, hn) = (old.len() / 2, new.len() / 2);
    one(out, &old[..ho], &new[..hn])?;
    one(out, &old[ho..], &new[hn..])
}

/// The differential patch file from the old to the new uncompressed full file, or `None` when the two do not differ
/// or a file cannot be walked.
pub fn make_diff(old_file: &[u8], new_file: &[u8]) -> Option<Vec<u8>> {
    let mut old = Side::new(old_file)?;
    let mut new = Side::new(new_file)?;
    let mut out = Vec::new();
    for v in [3u32, 2, MAX_BLOCK as u32, old_file.len() as u32, new_file.len() as u32] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&old_file[4..8]);
    out.extend_from_slice(&new_file[4..8]);
    let mut changed = false;
    let mut num: i32 = 0;
    loop {
        if old.file_remaining() != 0 && num <= 0 && old.rec_remaining == 0 {
            old.read_next()?;
        }
        if new.file_remaining() != 0 && num >= 0 && new.rec_remaining == 0 {
            new.read_next()?;
        }
        let mut full = false;
        match (old.guid, new.guid) {
            (Some(a), Some(b)) => num = match guid_key(&a).cmp(&guid_key(&b)) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            },
            (None, Some(_)) => {
                changed = true;
                num = 2;
            }
            (Some(_), None) => {
                changed = true;
                num = -2;
            }
            (None, None) => break,
        }
        if num == 0 && !old.buf.is_empty() && !new.buf.is_empty() && (old.buf.len() + old.rec.len() > MAX_BLOCK || new.buf.len() + new.rec.len() > MAX_BLOCK) {
            full = true;
        } else {
            if num != 0 {
                changed = true;
            } else if old.count == 2 && new.count == 2 {
                changed = header_name(&old) != header_name(&new);
            } else if old.rec != new.rec {
                changed = true;
            }
            if num <= 0 {
                if old.buf.len() + old.rec.len() <= MAX_BLOCK || old.rec.len() > MAX_BLOCK {
                    full |= old.consume();
                } else {
                    full = true;
                }
            }
            if num >= 0 {
                if new.buf.len() + new.rec.len() <= MAX_BLOCK || new.rec.len() > MAX_BLOCK {
                    full |= new.consume();
                } else {
                    full = true;
                }
            }
        }
        if full {
            write_patch_block(&mut out, &old.buf, &new.buf)?;
            old.buf.clear();
            new.buf.clear();
        }
    }
    if !old.buf.is_empty() || !new.buf.is_empty() {
        write_patch_block(&mut out, &old.buf, &new.buf)?;
    }
    changed.then_some(out)
}
