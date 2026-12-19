//! The extended buffer layer of MS-OXCRPC 2.2.2.1 / 3.1.4.2.1 (RPC_HEADER_EXT chains) and the ROP buffer
//! container of MS-OXCROPS 2.2.1 (`RopSize`, ROPs, server object handle table).

use crate::lz;
use crate::wire::{Reader, WireError, WireResult, Writer};

pub const FLAG_COMPRESSED: u16 = 0x0001;
pub const FLAG_XOR_MAGIC: u16 = 0x0002;
pub const FLAG_LAST: u16 = 0x0004;

/// `pulFlags` of Execute: what the client allows in the response.
pub const EXEC_NO_COMPRESSION: u32 = 0x0000_0001;
pub const EXEC_NO_XOR_MAGIC: u32 = 0x0000_0002;
pub const EXEC_CHAIN: u32 = 0x0000_0004;

/// Size of RPC_HEADER_EXT.
pub const HEADER_LEN: usize = 8;
/// A single payload must not exceed 32 KB (MS-OXCRPC 3.1.4.2.1).
pub const MAX_PAYLOAD: usize = 0x8000;
/// Most payloads a chain may hold (MS-OXCRPC 3.1.4.2.1.2.2).
pub const MAX_CHAIN: usize = 96;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpcHeaderExt {
    pub version: u16,
    pub flags: u16,
    pub size: u16,
    pub size_actual: u16,
}

impl RpcHeaderExt {
    pub fn read(r: &mut Reader<'_>) -> WireResult<Self> {
        Ok(Self { version: r.u16()?, flags: r.u16()?, size: r.u16()?, size_actual: r.u16()? })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u16(self.version).u16(self.flags).u16(self.size).u16(self.size_actual);
    }
}

/// Decodes a chain of extended buffers into their payloads, undoing obfuscation and compression per buffer.
/// The chain must end with a buffer carrying the Last flag and nothing may follow it.
pub fn parse_chain(buf: &[u8]) -> WireResult<Vec<Vec<u8>>> {
    let mut r = Reader::new(buf);
    let mut payloads = Vec::new();
    loop {
        if payloads.len() >= MAX_CHAIN {
            return Err(WireError::Invalid("too many extended buffers"));
        }
        let h = RpcHeaderExt::read(&mut r)?;
        if h.version != 0 {
            return Err(WireError::Invalid("unknown RPC_HEADER_EXT version"));
        }
        let mut data = r.bytes(h.size as usize)?.to_vec();
        if h.flags & FLAG_XOR_MAGIC != 0 {
            lz::xor_magic(&mut data);
        }
        if h.flags & FLAG_COMPRESSED != 0 {
            data = lz::decompress(&data, h.size_actual as usize)?;
        } else if h.size != h.size_actual {
            return Err(WireError::Invalid("uncompressed buffer with differing sizes"));
        }
        payloads.push(data);
        if h.flags & FLAG_LAST != 0 {
            break;
        }
    }
    if !r.is_empty() {
        return Err(WireError::Invalid("data after the last extended buffer"));
    }
    Ok(payloads)
}

/// How to encode a response chain.
#[derive(Debug, Clone, Copy)]
pub struct Encoding {
    /// Compress payloads of at least this size when that makes them smaller; `None` never compresses.
    pub compress_min: Option<usize>,
    pub xor: bool,
}

impl Encoding {
    pub const PLAIN: Encoding = Encoding { compress_min: None, xor: false };

    /// What the server does given the client's Execute flags.
    // TODO(live): confirm against Outlook that compressed responses are accepted (the algorithm is exercised
    // against the spec's rules only); set `compress_min` to None to turn compression off.
    pub fn for_client(flags: u32) -> Self {
        Self {
            compress_min: (flags & EXEC_NO_COMPRESSION == 0).then_some(2048),
            xor: flags & EXEC_NO_XOR_MAGIC == 0,
        }
    }
}

/// Builds an extended buffer chain from payloads. Each payload is limited to 32 KB.
pub fn build_chain(payloads: &[Vec<u8>], enc: Encoding) -> WireResult<Vec<u8>> {
    let mut w = Writer::new();
    let count = payloads.len().max(1);
    let empty = Vec::new();
    for i in 0..count {
        let p = payloads.get(i).unwrap_or(&empty);
        if p.len() > MAX_PAYLOAD {
            return Err(WireError::Invalid("payload exceeds 32 KB"));
        }
        let mut flags = if i + 1 == count { FLAG_LAST } else { 0 };
        let mut data = None;
        if let Some(min) = enc.compress_min
            && p.len() >= min
        {
            let c = lz::compress(p);
            if c.len() < p.len() {
                flags |= FLAG_COMPRESSED;
                data = Some(c);
            }
        }
        let mut data = data.unwrap_or_else(|| p.clone());
        if enc.xor {
            flags |= FLAG_XOR_MAGIC;
            lz::xor_magic(&mut data);
        }
        RpcHeaderExt { version: 0, flags, size: data.len() as u16, size_actual: p.len() as u16 }.write(&mut w);
        w.bytes(&data);
    }
    Ok(w.into_vec())
}

/// Clears the Last flag of a one-payload chain (one built by [`build_chain`]), so another buffer can follow it.
pub fn clear_last(buf: &mut [u8]) {
    if let Some(f) = buf.get_mut(2..4) {
        let flags = u16::from_le_bytes([f[0], f[1]]) & !FLAG_LAST;
        f.copy_from_slice(&flags.to_le_bytes());
    }
}

/// A parsed ROP buffer: the ROPs and the server object handle table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RopBuffer {
    /// The `RopsList` bytes (without the 2-byte `RopSize`).
    pub rops: Vec<u8>,
    pub handles: Vec<u32>,
}

impl RopBuffer {
    pub fn parse(buf: &[u8]) -> WireResult<Self> {
        let mut r = Reader::new(buf);
        let size = r.u16()? as usize;
        if size < 2 {
            return Err(WireError::Invalid("RopSize smaller than its own field"));
        }
        let rops = r.bytes(size - 2)?.to_vec();
        let table = r.rest();
        if !table.len().is_multiple_of(4) {
            return Err(WireError::Invalid("server object handle table is not a multiple of 4 bytes"));
        }
        let handles = table.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect();
        Ok(Self { rops, handles })
    }

    /// Parses the payloads of a request. Only the first has a handle table; each later one is a `RopSize` and one ROP
    /// that continues the last ROP of the first. Returns the first buffer and the data of the later ones, in order.
    // RopWriteStreamExtended, RopFastTransferDestinationPutBuffer and RopFastTransferDestinationPutBufferExtended, the
    // only ROPs that chain. Anything else is a BufferParseException, before any ROP is executed.
    pub fn parse_request(payloads: &[Vec<u8>]) -> WireResult<(Self, Vec<Vec<u8>>)> {
        use crate::ropids as id;
        let (first, later) = payloads.split_first().ok_or(WireError::Invalid("no ROP buffer"))?;
        let first = Self::parse(first)?;
        if later.is_empty() {
            return Ok((first, Vec::new()));
        }
        let mut r = Reader::new(&first.rops);
        let mut last = 0;
        while !r.is_empty() {
            last = r.pos();
            let rop = r.u8()?;
            id::skip_request(rop, &mut r)?;
        }
        // RopId, LogonId, handle index.
        let head = first.rops.get(last..last + 3).ok_or(WireError::Invalid("a chained buffer without a ROP to continue"))?;
        if !matches!(head[0], id::WRITE_STREAM_EXTENDED | id::FAST_TRANSFER_DESTINATION_PUT_BUFFER | id::FAST_TRANSFER_DESTINATION_PUT_BUFFER_EXTENDED) {
            return Err(WireError::Invalid("not a chainable ROP"));
        }
        let mut chunks = Vec::with_capacity(later.len());
        for p in later {
            let mut r = Reader::new(p);
            if r.u16()? as usize != p.len() {
                return Err(WireError::Invalid("a chained buffer with a handle table"));
            }
            if r.bytes(3)? != head {
                return Err(WireError::Invalid("a chained ROP that does not continue the last one"));
            }
            let n = r.u16()? as usize;
            chunks.push(r.bytes(n)?.to_vec());
            if !r.is_empty() {
                return Err(WireError::Invalid("more than one ROP in a chained buffer"));
            }
        }
        Ok((first, chunks))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u16((self.rops.len() + 2).min(u16::MAX as usize) as u16).bytes(&self.rops);
        for h in &self.handles {
            w.u32(*h);
        }
        w.into_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let h = RpcHeaderExt { version: 0, flags: FLAG_LAST | FLAG_XOR_MAGIC, size: 10, size_actual: 10 };
        let mut w = Writer::new();
        h.write(&mut w);
        assert_eq!(w.as_slice(), &[0, 0, 6, 0, 10, 0, 10, 0]);
        assert_eq!(RpcHeaderExt::read(&mut Reader::new(w.as_slice())).unwrap(), h);
    }

    #[test]
    fn plain_xor_and_compressed_chains() {
        let big: Vec<u8> = b"mailbox ".repeat(1000);
        let payloads = vec![b"first".to_vec(), big.clone(), vec![]];
        for enc in [
            Encoding::PLAIN,
            Encoding { compress_min: None, xor: true },
            Encoding { compress_min: Some(16), xor: false },
            Encoding { compress_min: Some(16), xor: true },
        ] {
            let chain = build_chain(&payloads, enc).unwrap();
            assert_eq!(parse_chain(&chain).unwrap(), payloads, "{enc:?}");
        }
        // Compression really happened for the big payload, and only it.
        let chain = build_chain(&payloads, Encoding { compress_min: Some(16), xor: false }).unwrap();
        assert!(chain.len() < big.len() / 2);
        // Exactly the last header has the Last flag.
        let mut r = Reader::new(&chain);
        let mut lasts = vec![];
        loop {
            let h = RpcHeaderExt::read(&mut r).unwrap();
            r.skip(h.size as usize).unwrap();
            lasts.push(h.flags & FLAG_LAST != 0);
            if r.is_empty() {
                break;
            }
        }
        assert_eq!(lasts, vec![false, false, true]);
    }

    #[test]
    fn empty_payload_chain() {
        let chain = build_chain(&[], Encoding::PLAIN).unwrap();
        assert_eq!(chain, vec![0, 0, 4, 0, 0, 0, 0, 0]);
        assert_eq!(parse_chain(&chain).unwrap(), vec![Vec::<u8>::new()]);
    }

    #[test]
    fn client_flags_select_encoding() {
        let e = Encoding::for_client(0);
        assert!(e.xor && e.compress_min.is_some());
        let e = Encoding::for_client(EXEC_NO_COMPRESSION | EXEC_NO_XOR_MAGIC);
        assert!(!e.xor && e.compress_min.is_none());
    }

    #[test]
    fn malformed_chains_are_rejected() {
        let good = build_chain(&[b"abc".to_vec()], Encoding::PLAIN).unwrap();
        // Truncated payload / header, trailing garbage, missing Last, bad version, size mismatch.
        assert!(parse_chain(&good[..good.len() - 1]).is_err());
        assert!(parse_chain(&good[..4]).is_err());
        assert!(parse_chain(&[]).is_err());
        let mut v = good.clone();
        v.push(0);
        assert!(parse_chain(&v).is_err());
        let mut v = good.clone();
        v[2] = 0; // flags: no Last
        assert!(parse_chain(&v).is_err());
        let mut v = good.clone();
        v[0] = 1;
        assert!(parse_chain(&v).is_err());
        let mut v = good.clone();
        v[6] = 9; // SizeActual != Size without Compressed
        assert!(parse_chain(&v).is_err());
        // Compressed flag with garbage.
        let bad = [0, 0, 5, 0, 3, 0, 40, 0, 1, 2, 3];
        assert!(parse_chain(&bad).is_err());
        // Oversized payloads cannot be built.
        assert!(build_chain(&[vec![0; MAX_PAYLOAD + 1]], Encoding::PLAIN).is_err());
    }

    #[test]
    fn rop_buffer_examples_from_oxcrops() {
        // 4.1 empty buffer.
        let b = RopBuffer::parse(&[0x02, 0x00]).unwrap();
        assert_eq!(b, RopBuffer::default());
        assert_eq!(b.encode(), vec![0x02, 0x00]);
        // 4.2 single ROP request with a handle table of two entries.
        let raw = [0x09, 0x00, 0x15, 0x01, 0x01, 0x02, 0x01, 0xFF, 0x0F, 0x6D, 0, 0, 0, 0x56, 0, 0, 0];
        let b = RopBuffer::parse(&raw).unwrap();
        assert_eq!(b.rops, vec![0x15, 0x01, 0x01, 0x02, 0x01, 0xFF, 0x0F]);
        assert_eq!(b.handles, vec![0x6D, 0x56]);
        assert_eq!(b.encode(), raw);
        // 4.4 RopRelease x2.
        let raw = [0x08, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0x6F, 0, 0, 0, 0x6E, 0, 0, 0];
        let b = RopBuffer::parse(&raw).unwrap();
        assert_eq!(b.rops.len(), 6);
        assert_eq!(b.handles, vec![0x6F, 0x6E]);
    }

    #[test]
    fn rop_buffer_rejects_garbage() {
        assert!(RopBuffer::parse(&[]).is_err());
        assert!(RopBuffer::parse(&[1, 0]).is_err());
        assert!(RopBuffer::parse(&[0x10, 0]).is_err());
        assert!(RopBuffer::parse(&[2, 0, 1, 2, 3]).is_err());
    }
}
