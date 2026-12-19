//! The LZ77/DIRECT2 payload compression of MS-OXCRPC 3.1.4.1.1.2 and the XOR obfuscation of 3.1.4.1.1.3.
//!
//! Format: the stream is a series of 32-bit little-endian bitmasks, each followed by the items it
//! describes, most significant bit first. A 0 bit is one literal byte. A 1 bit is a 2-byte match
//! `(offset - 1) << 3 | length_code` (13-bit offset, so a window of 8192); `length_code` 0..=6 means a
//! length of 3..=9, and 7 means the length continues in a "shared" nibble (two matches share one byte,
//! low nibble first), then an extra byte, then a 16-bit value (see the doc comments below). The bit after
//! the last item is a 1 (an end marker); unused bits of the final bitmask are also 1.
//!
//! The decoder is told the uncompressed size (RPC_HEADER_EXT.SizeActual) and stops there.

use crate::wire::{WireError, WireResult};

const WINDOW: usize = 8192;
const MIN_MATCH: usize = 3;
/// A match of at most `65535 + 3` bytes can be expressed.
const MAX_MATCH: usize = 65535 + MIN_MATCH;
const HASH_BITS: usize = 13;
const MAX_CHAIN: usize = 32;

/// Applies (or removes) the 0xA5 obfuscation. The operation is its own inverse.
pub fn xor_magic(data: &mut [u8]) {
    for b in data {
        *b ^= 0xA5;
    }
}

fn hash3(b: &[u8]) -> usize {
    let v = u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16;
    (v.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

struct Encoder {
    out: Vec<u8>,
    flags_at: usize,
    flags: u32,
    used: u32,
    /// Index of an output byte whose high nibble is still free for the next long match.
    nibble_at: Option<usize>,
}

impl Encoder {
    fn new() -> Self {
        let mut e = Self { out: Vec::new(), flags_at: 0, flags: 0, used: 0, nibble_at: None };
        e.out.extend_from_slice(&[0; 4]);
        e
    }

    /// Starts a new bitmask when the current one is full. Done lazily so the mask lands right before the
    /// first item it describes.
    fn begin_item(&mut self) {
        if self.used == 32 {
            self.flush_flags();
            self.flags_at = self.out.len();
            self.out.extend_from_slice(&[0; 4]);
            self.flags = 0;
            self.used = 0;
        }
    }

    fn bit(&mut self, one: bool) {
        self.begin_item();
        if one {
            self.flags |= 1 << (31 - self.used);
        }
        self.used += 1;
    }

    fn flush_flags(&mut self) {
        self.out[self.flags_at..self.flags_at + 4].copy_from_slice(&self.flags.to_le_bytes());
    }

    fn literal(&mut self, b: u8) {
        self.bit(false);
        self.out.push(b);
    }

    fn matched(&mut self, offset: usize, len: usize) {
        debug_assert!((1..=WINDOW).contains(&offset) && (MIN_MATCH..=MAX_MATCH).contains(&len));
        self.bit(true);
        let code = len - MIN_MATCH;
        let meta = ((offset - 1) << 3) as u16 | code.min(7) as u16;
        self.out.extend_from_slice(&meta.to_le_bytes());
        if code < 7 {
            return;
        }
        let extra = code - 7;
        let nibble = extra.min(15) as u8;
        match self.nibble_at.take() {
            Some(at) => self.out[at] |= nibble << 4,
            None => {
                self.nibble_at = Some(self.out.len());
                self.out.push(nibble);
            }
        }
        if extra >= 15 {
            let rest = code - 22;
            if rest < 255 {
                self.out.push(rest as u8);
            } else {
                self.out.push(255);
                self.out.extend_from_slice(&(code as u16).to_le_bytes());
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        // End marker: a 1 bit, then all remaining bits of the mask as 1. If the mask is exactly full, a
        // new mask consisting of the end marker is still required.
        if self.used == 32 {
            self.flush_flags();
            self.out.extend_from_slice(&u32::MAX.to_le_bytes());
        } else {
            self.flags |= u32::MAX >> self.used;
            self.flush_flags();
        }
        self.out
    }
}

/// Compresses `input` (at most 64 KiB; the RPC header cannot describe more).
pub fn compress(input: &[u8]) -> Vec<u8> {
    let mut enc = Encoder::new();
    let n = input.len();
    let mut head = vec![usize::MAX; 1 << HASH_BITS];
    let mut prev = vec![usize::MAX; n];
    let insert = |i: usize, head: &mut [usize], prev: &mut [usize]| {
        if i + MIN_MATCH <= n {
            let h = hash3(&input[i..]);
            prev[i] = head[h];
            head[h] = i;
        }
    };
    let mut i = 0;
    while i < n {
        let mut best = (0usize, 0usize);
        if i + MIN_MATCH <= n {
            let mut cand = head[hash3(&input[i..])];
            let mut tries = 0;
            while cand != usize::MAX && i - cand <= WINDOW && tries < MAX_CHAIN {
                let max = (n - i).min(MAX_MATCH);
                let mut l = 0;
                while l < max && input[cand + l] == input[i + l] {
                    l += 1;
                }
                if l > best.1 {
                    best = (i - cand, l);
                    if l == max {
                        break;
                    }
                }
                cand = prev[cand];
                tries += 1;
            }
        }
        if best.1 >= MIN_MATCH {
            enc.matched(best.0, best.1);
            for k in 0..best.1 {
                insert(i + k, &mut head, &mut prev);
            }
            i += best.1;
        } else {
            enc.literal(input[i]);
            insert(i, &mut head, &mut prev);
            i += 1;
        }
    }
    enc.finish()
}

/// Decompresses `input` into exactly `expected` bytes.
pub fn decompress(input: &[u8], expected: usize) -> WireResult<Vec<u8>> {
    let bad = |what| WireError::Invalid(what);
    let mut out: Vec<u8> = Vec::with_capacity(expected.min(1 << 20));
    let mut pos = 0usize;
    let mut flags = 0u32;
    let mut left = 0u32;
    let mut nibble_at: Option<usize> = None;
    let byte = |pos: &mut usize| -> WireResult<u8> {
        let b = *input.get(*pos).ok_or(WireError::Invalid("compressed data truncated"))?;
        *pos += 1;
        Ok(b)
    };
    while out.len() < expected {
        if left == 0 {
            let w = input.get(pos..pos + 4).ok_or(bad("compressed data truncated"))?;
            flags = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
            pos += 4;
            left = 32;
        }
        let is_match = flags >> 31 != 0;
        flags <<= 1;
        left -= 1;
        if !is_match {
            out.push(byte(&mut pos)?);
            continue;
        }
        let lo = byte(&mut pos)?;
        let hi = byte(&mut pos)?;
        let meta = u16::from_le_bytes([lo, hi]) as usize;
        let offset = (meta >> 3) + 1;
        let mut len = meta & 7;
        if len == 7 {
            len = match nibble_at.take() {
                Some(at) => (input[at] >> 4) as usize,
                None => {
                    nibble_at = Some(pos);
                    (byte(&mut pos)? & 0x0F) as usize
                }
            };
            if len == 15 {
                let b = byte(&mut pos)? as usize;
                len = if b == 255 {
                    let l = byte(&mut pos)? as usize;
                    let h = byte(&mut pos)? as usize;
                    let mut v = l | h << 8;
                    if v == 0 {
                        let b4 = [byte(&mut pos)?, byte(&mut pos)?, byte(&mut pos)?, byte(&mut pos)?];
                        v = u32::from_le_bytes(b4) as usize;
                    }
                    v.checked_sub(22).ok_or(bad("bad match length"))?
                } else {
                    b
                };
                len += 15;
            }
            len += 7;
        }
        len += MIN_MATCH;
        if offset > out.len() {
            return Err(bad("match offset before start of data"));
        }
        if out.len() + len > expected {
            return Err(bad("compressed data longer than declared size"));
        }
        let start = out.len() - offset;
        for k in 0..len {
            let b = out[start + k];
            out.push(b);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xor_is_involution() {
        let mut v = vec![0u8, 1, 0xA5, 0xFF];
        xor_magic(&mut v);
        assert_eq!(v, vec![0xA5, 0xA4, 0, 0x5A]);
        xor_magic(&mut v);
        assert_eq!(v, vec![0u8, 1, 0xA5, 0xFF]);
    }

    /// The MS-OXCRPC 3.1.4.1.1.2.2.1 example: "ABCABCDEF" is `ABC`, a match, `DEF` and the end marker.
    #[test]
    fn spec_abcabcdef_example() {
        let c = compress(b"ABCABCDEF");
        // bitmask 0001 0001 then 1s (end marker + padding), literals, match (offset 3, length 3), literals.
        assert_eq!(c, vec![0xFF, 0xFF, 0xFF, 0x11, b'A', b'B', b'C', 0x10, 0x00, b'D', b'E', b'F']);
        assert_eq!(decompress(&c, 9).unwrap(), b"ABCABCDEF");
    }

    /// The spec's metadata example: 0x0018 is offset 4, length 3.
    #[test]
    fn spec_metadata_example() {
        // Mask: 4 literals then a match; payload "WXYZ" then copy 3 bytes from 4 back.
        let c = [0x00, 0x00, 0x00, 0x08, b'W', b'X', b'Y', b'Z', 0x18, 0x00];
        assert_eq!(decompress(&c, 7).unwrap(), b"WXYZWXY");
    }

    #[test]
    fn spec_length_encodings() {
        // Lengths at every boundary of the length representation: 3..=9 inline, 10..=24 nibble, 25..=279
        // extra byte, 280.. 16-bit.
        for len in [3usize, 9, 10, 17, 24, 25, 26, 100, 279, 280, 281, 1000, 40000, 65538] {
            let mut data = vec![7u8; 1];
            data.extend(std::iter::repeat_n(7u8, len));
            let c = compress(&data);
            assert!(c.len() < data.len() || len < 5, "len {len} did not compress");
            assert_eq!(decompress(&c, data.len()).unwrap(), data, "len {len}");
        }
    }

    #[test]
    fn nibble_sharing_between_consecutive_long_matches() {
        // Two long matches in a row must share one nibble byte (low nibble then high nibble).
        let mut e = Encoder::new();
        e.literal(1);
        e.matched(1, 10); // nibble 0
        e.matched(1, 12); // nibble 2, shares the byte
        let out = e.finish();
        // mask(4) | lit | meta(2) | shared nibble byte | meta(2)
        assert_eq!(out.len(), 4 + 1 + 2 + 1 + 2);
        assert_eq!(out[7], 0x20);
        assert_eq!(decompress(&out, 1 + 10 + 12).unwrap(), vec![1u8; 23]);
    }

    #[test]
    fn roundtrip_assorted() {
        let mut seed = 12345u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as u8
        };
        let mut cases: Vec<Vec<u8>> = vec![
            vec![],
            vec![1],
            b"ab".to_vec(),
            b"abcabcabcabcabcabcabc".to_vec(),
            (0..=255u8).collect(),
            vec![0; 70000 % 65536],
            (0..30000).map(|_| rnd()).collect(),
            (0..30000).map(|i| (i % 7) as u8).collect(),
            b"The quick brown fox jumps over the lazy dog. ".repeat(500),
        ];
        // Mixed compressible and random sections, sizes straddling 32-bit mask boundaries.
        for n in [31, 32, 33, 63, 64, 65, 95] {
            cases.push((0..n).map(|i| if i % 5 == 0 { rnd() } else { b'x' }).collect());
            cases.push((0..n).map(|_| rnd()).collect());
        }
        for d in cases {
            let c = compress(&d);
            assert_eq!(decompress(&c, d.len()).unwrap_or_else(|e| panic!("len {} head {:?}: {e}", d.len(), &d[..d.len().min(12)])), d, "len {}", d.len());
        }
    }

    #[test]
    fn corrupt_input_is_rejected_not_panicking() {
        // Truncated, match before start, over-long, wrong declared size.
        assert!(decompress(&[], 1).is_err());
        assert!(decompress(&[0, 0, 0], 1).is_err());
        assert!(decompress(&[0, 0, 0, 0x80, 0x08, 0x00], 3).is_err());
        let c = compress(b"hello hello hello hello");
        assert!(decompress(&c, 8).is_err());
        assert!(decompress(&c[..c.len() - 2], 23).is_err());
        assert!(decompress(&c, 1000).is_err());
        // Fuzz-ish: random bytes never panic.
        let mut s = 1u32;
        for _ in 0..2000 {
            let v: Vec<u8> = (0..40)
                .map(|_| {
                    s = s.wrapping_mul(1103515245).wrapping_add(12345);
                    (s >> 16) as u8
                })
                .collect();
            let _ = decompress(&v, 300);
        }
    }
}
