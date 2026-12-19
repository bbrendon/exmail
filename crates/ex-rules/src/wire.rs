//! Bounds-checked little-endian reader and writer used by every codec in this crate.
//!
//! All reads return `Err` instead of panicking, and nothing allocates based on an unchecked
//! client-supplied length: `bytes(n)` borrows from the input, and count-prefixed arrays must call
//! [`Reader::check_count`] before reserving.

use std::fmt;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    /// Fewer bytes remain than the field needs.
    Eof { needed: usize, remaining: usize },
    /// A field has a value the format does not allow.
    Invalid(&'static str),
    /// The format allows this but this implementation does not (yet).
    Unsupported(&'static str),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Eof { needed, remaining } => write!(f, "buffer too short: need {needed}, have {remaining}"),
            Self::Invalid(what) => write!(f, "invalid data: {what}"),
            Self::Unsupported(what) => write!(f, "unsupported: {what}"),
        }
    }
}

impl std::error::Error for WireError {}

pub type WireResult<T> = Result<T, WireError>;

/// A cursor over a byte slice.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    /// The bytes consumed since position `start` (for keeping the wire form of a value that was just parsed).
    pub fn slice_from(&self, start: usize) -> &'a [u8] {
        &self.buf[start.min(self.pos)..self.pos]
    }

    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    fn take(&mut self, n: usize) -> WireResult<&'a [u8]> {
        if self.remaining() < n {
            return Err(WireError::Eof { needed: n, remaining: self.remaining() });
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn skip(&mut self, n: usize) -> WireResult<()> {
        self.take(n).map(|_| ())
    }

    /// Peeks the next byte without consuming it.
    pub fn peek_u8(&self) -> WireResult<u8> {
        self.buf.get(self.pos).copied().ok_or(WireError::Eof { needed: 1, remaining: 0 })
    }

    pub fn u8(&mut self) -> WireResult<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> WireResult<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap_or_default()))
    }

    pub fn u32(&mut self) -> WireResult<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap_or_default()))
    }

    pub fn u64(&mut self) -> WireResult<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap_or_default()))
    }

    pub fn i16(&mut self) -> WireResult<i16> {
        Ok(self.u16()? as i16)
    }

    pub fn i32(&mut self) -> WireResult<i32> {
        Ok(self.u32()? as i32)
    }

    pub fn i64(&mut self) -> WireResult<i64> {
        Ok(self.u64()? as i64)
    }

    pub fn f32(&mut self) -> WireResult<f32> {
        Ok(f32::from_bits(self.u32()?))
    }

    pub fn f64(&mut self) -> WireResult<f64> {
        Ok(f64::from_bits(self.u64()?))
    }

    /// `n` raw bytes, borrowed from the input.
    pub fn bytes(&mut self, n: usize) -> WireResult<&'a [u8]> {
        self.take(n)
    }

    /// Everything that is left.
    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.buf[self.pos..];
        self.pos = self.buf.len();
        s
    }

    /// A sub-reader over the next `n` bytes (advances this reader past them).
    pub fn sub(&mut self, n: usize) -> WireResult<Reader<'a>> {
        Ok(Reader::new(self.take(n)?))
    }

    /// A GUID in its little-endian "flat" wire form (Data1..Data3 little-endian).
    pub fn guid(&mut self) -> WireResult<Uuid> {
        let b: [u8; 16] = self.take(16)?.try_into().unwrap_or_default();
        Ok(Uuid::from_bytes_le(b))
    }

    /// Rejects a count that cannot possibly fit in the remaining input given the smallest element size.
    pub fn check_count(&self, count: usize, min_elem: usize) -> WireResult<()> {
        if count.checked_mul(min_elem.max(1)).is_none_or(|total| total > self.remaining()) {
            return Err(WireError::Eof { needed: count.saturating_mul(min_elem.max(1)), remaining: self.remaining() });
        }
        Ok(())
    }

    /// A NUL-terminated 8-bit string (terminator consumed, not returned).
    pub fn cstr(&mut self) -> WireResult<&'a [u8]> {
        let rest = &self.buf[self.pos..];
        let n = rest.iter().position(|&b| b == 0).ok_or(WireError::Invalid("unterminated string"))?;
        self.pos += n + 1;
        Ok(&rest[..n])
    }

    /// A NUL-terminated string of 8-bit characters, decoded lossily as UTF-8.
    pub fn cstr_lossy(&mut self) -> WireResult<String> {
        Ok(String::from_utf8_lossy(self.cstr()?).into_owned())
    }

    /// A NUL-terminated UTF-16LE string (terminator consumed, not returned).
    pub fn utf16z(&mut self) -> WireResult<String> {
        let rest = &self.buf[self.pos..];
        let mut units = Vec::new();
        let mut i = 0;
        loop {
            let Some(pair) = rest.get(i..i + 2) else {
                return Err(WireError::Invalid("unterminated unicode string"));
            };
            i += 2;
            let u = u16::from_le_bytes([pair[0], pair[1]]);
            if u == 0 {
                break;
            }
            units.push(u);
        }
        self.pos += i;
        Ok(String::from_utf16_lossy(&units))
    }
}

/// A growable output buffer with little-endian writers.
#[derive(Debug, Default, Clone)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }

    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn i16(&mut self, v: i16) -> &mut Self {
        self.u16(v as u16)
    }

    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.u32(v as u32)
    }

    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.u64(v as u64)
    }

    pub fn f32(&mut self, v: f32) -> &mut Self {
        self.u32(v.to_bits())
    }

    pub fn f64(&mut self, v: f64) -> &mut Self {
        self.u64(v.to_bits())
    }

    pub fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(v);
        self
    }

    pub fn zeros(&mut self, n: usize) -> &mut Self {
        self.buf.resize(self.buf.len() + n, 0);
        self
    }

    pub fn guid(&mut self, g: &Uuid) -> &mut Self {
        self.bytes(&g.to_bytes_le())
    }

    /// A NUL-terminated 8-bit string.
    pub fn cstr(&mut self, s: &str) -> &mut Self {
        self.bytes(s.as_bytes()).u8(0)
    }

    /// A NUL-terminated UTF-16LE string.
    pub fn utf16z(&mut self, s: &str) -> &mut Self {
        for u in s.encode_utf16() {
            self.u16(u);
        }
        self.u16(0)
    }

    /// Overwrites a previously written `u16` (used for back-patched sizes).
    pub fn patch_u16(&mut self, at: usize, v: u16) {
        if let Some(dst) = self.buf.get_mut(at..at + 2) {
            dst.copy_from_slice(&v.to_le_bytes());
        }
    }

    pub fn patch_u32(&mut self, at: usize, v: u32) {
        if let Some(dst) = self.buf.get_mut(at..at + 4) {
            dst.copy_from_slice(&v.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_bounds() {
        let mut w = Writer::new();
        w.u8(1).u16(0x0302).u32(0x07060504).u64(0x0f0e0d0c0b0a0908).i16(-2).f64(1.5);
        let v = w.into_vec();
        let mut r = Reader::new(&v);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.u16().unwrap(), 0x0302);
        assert_eq!(r.u32().unwrap(), 0x07060504);
        assert_eq!(r.u64().unwrap(), 0x0f0e0d0c0b0a0908);
        assert_eq!(r.i16().unwrap(), -2);
        assert_eq!(r.f64().unwrap(), 1.5);
        assert!(r.is_empty());
        assert!(matches!(r.u8(), Err(WireError::Eof { .. })));
    }

    #[test]
    fn strings() {
        let mut w = Writer::new();
        w.cstr("abc").utf16z("hé€");
        let v = w.into_vec();
        let mut r = Reader::new(&v);
        assert_eq!(r.cstr().unwrap(), b"abc");
        assert_eq!(r.utf16z().unwrap(), "hé€");
        assert!(r.cstr().is_err());
        // Unterminated strings are errors, not panics.
        assert!(Reader::new(b"abc").cstr().is_err());
        assert!(Reader::new(&[0x61, 0x00, 0x62]).utf16z().is_err());
    }

    #[test]
    fn guid_is_flat_little_endian() {
        let g = Uuid::parse_str("00112233-4455-6677-8899-aabbccddeeff").unwrap();
        let mut w = Writer::new();
        w.guid(&g);
        assert_eq!(w.as_slice(), &[0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]);
        assert_eq!(Reader::new(w.as_slice()).guid().unwrap(), g);
    }

    #[test]
    fn hostile_counts_rejected() {
        let r = Reader::new(&[0u8; 8]);
        assert!(r.check_count(usize::MAX, 4).is_err());
        assert!(r.check_count(2, 4).is_ok());
        assert!(r.check_count(3, 4).is_err());
        assert!(r.check_count(3, 0).is_ok());
        assert!(r.check_count(9, 1).is_err());
    }
}
