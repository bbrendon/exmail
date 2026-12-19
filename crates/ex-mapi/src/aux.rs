//! Auxiliary buffers (MS-OXCRPC 3.1.4.1.2 and 2.2.2.2): client performance data and capability blocks that
//! travel next to Connect/Execute requests. This server reads them only to validate framing and reports what
//! it saw; nothing in them changes behaviour, so malformed buffers are tolerated (and counted as such).

use crate::ext;
use crate::wire::{Reader, WireResult};

/// One AUX_HEADER block (the payload is kept raw).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuxBlock {
    pub version: u8,
    pub block_type: u8,
    pub data: Vec<u8>,
}

/// Parses an auxiliary buffer: an extended buffer chain whose payload is a sequence of AUX_HEADERs
/// (`Size u16` counting the header, `Version u8`, `Type u8`, data). An empty buffer has no blocks.
pub fn parse(buf: &[u8]) -> WireResult<Vec<AuxBlock>> {
    if buf.is_empty() {
        return Ok(Vec::new());
    }
    let payload: Vec<u8> = ext::parse_chain(buf)?.concat();
    let mut r = Reader::new(&payload);
    let mut out = Vec::new();
    while !r.is_empty() {
        let size = r.u16()? as usize;
        let version = r.u8()?;
        let block_type = r.u8()?;
        let data = r.bytes(size.checked_sub(4).ok_or(crate::wire::WireError::Invalid("AUX_HEADER size"))?)?.to_vec();
        out.push(AuxBlock { version, block_type, data });
        if out.len() > 1024 {
            return Err(crate::wire::WireError::Invalid("too many auxiliary blocks"));
        }
    }
    Ok(out)
}

/// Like [`parse`] but never fails: unreadable buffers yield no blocks (they are ignored, not fatal).
pub fn parse_lenient(buf: &[u8]) -> Vec<AuxBlock> {
    parse(buf).unwrap_or_default()
}

// ---- server output blocks -------------------------------------------------------------------------------------

/// AUX_HEADER type codes of the blocks the server writes.
pub const TYPE_CLIENT_CONTROL: u8 = 10;
pub const TYPE_EX_ORG_INFO: u8 = 23;
pub const TYPE_MAPI_ENDPOINT: u8 = 67;
pub const TYPE_SERVER_CAPABILITIES: u8 = 70;
pub const TYPE_ENDPOINT_CAPABILITIES: u8 = 72;
pub const TYPE_SERVER_SESSION_INFO: u8 = 75;

/// ServerCapabilityFlags: PackedFastTransferUploadBuffers | PackedWriteStreamExtendedUploadBuffers |
/// UltraLargePackedDownloadBuffers (MAPI/HTTP). FullUnicodeAddresses (EAI) is off: the EAISupport feature is disabled
/// in Mapi.Settings.ini.
const SERVER_CAPABILITIES: u32 = 1 | 2 | 8;
/// ExOrgInfoFlags.UseAutoDiscoverForPublicFolderConfiguration: no public folder mailbox (UserManager.GetExOrgInfoFlags).
const EX_ORG_INFO_FLAGS: u32 = 2;
/// ClientControlFlags EnablePerfSendToServer | EnableCompression | EnableHttpTunneling, expiring after 7 days (ms).
const CLIENT_CONTROL_FLAGS: u32 = 1 | 4 | 8;
const CLIENT_CONTROL_EXPIRY_MS: u32 = 7 * 24 * 3600 * 1000;

fn block(block_type: u8, version: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&((body.len() + 4) as u16).to_le_bytes());
    out.push(version);
    out.push(block_type);
    out.extend_from_slice(body);
    out
}

/// The blocks every Connect answer starts with: MapiEndpoint (RpcClientAccess, this server's FQDN), ServerCapabilities and
/// EndpointCapabilities (SingleEndpoint).
pub fn server_info_blocks(fqdn: &str) -> Vec<u8> {
    let name = fqdn.as_bytes();
    let name = &name[..name.len().min(254)];
    let mut ep = vec![2u8, name.len() as u8];
    ep.extend_from_slice(name);
    let mut out = block(TYPE_MAPI_ENDPOINT, 2, &ep);
    out.extend(block(TYPE_SERVER_CAPABILITIES, 1, &SERVER_CAPABILITIES.to_le_bytes()));
    out.extend(block(TYPE_ENDPOINT_CAPABILITIES, 1, &1u32.to_le_bytes()));
    out
}

/// The blocks a successful Connect adds: ExOrgInfo,
/// ServerSessionInfo (`ClientAccessServer=..,ConnectTime=..,ConnectionID=..`) and ClientControl.
pub fn connect_success_blocks(fqdn: &str, connect_time: &str, connection_id: u32) -> Vec<u8> {
    let mut out = block(TYPE_EX_ORG_INFO, 1, &EX_ORG_INFO_FLAGS.to_le_bytes());
    // ServerSessionInfo: a u16 offset of the UTF-16 string (counted from the start of the block, 6 = right after it).
    let info = format!("ClientAccessServer={fqdn},ConnectTime={connect_time},ConnectionID={connection_id}");
    let mut body = 6u16.to_le_bytes().to_vec();
    for u in info.encode_utf16().chain(std::iter::once(0)) {
        body.extend_from_slice(&u.to_le_bytes());
    }
    out.extend(block(TYPE_SERVER_SESSION_INFO, 1, &body));
    let mut cc = CLIENT_CONTROL_FLAGS.to_le_bytes().to_vec();
    cc.extend_from_slice(&CLIENT_CONTROL_EXPIRY_MS.to_le_bytes());
    out.extend(block(TYPE_CLIENT_CONTROL, 1, &cc));
    out
}

/// Wraps serialized blocks as the response's auxiliary buffer: one RPC_HEADER_EXT, neither compressed nor XOR-masked
/// No blocks give
/// an empty buffer.
pub fn wrap_output(blocks: &[u8]) -> Vec<u8> {
    if blocks.is_empty() {
        return Vec::new();
    }
    ext::build_chain(&[blocks.to_vec()], ext::Encoding::PLAIN).unwrap_or_default()
}

/// The next connection id.
pub fn next_connection_id() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static LAST: AtomicU32 = AtomicU32::new(0);
    1 + LAST.fetch_add(1, Ordering::Relaxed).wrapping_add(1) % 268_435_456
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext::{Encoding, build_chain};

    #[test]
    fn connect_blocks_roundtrip_with_the_parser() {
        let mut all = server_info_blocks("mail.example.com");
        all.extend(connect_success_blocks("mail.example.com", "12/11/2026 9:05:03 AM", 7));
        let buf = wrap_output(&all);
        let blocks = parse(&buf).unwrap();
        let types: Vec<u8> = blocks.iter().map(|b| b.block_type).collect();
        assert_eq!(types, [67, 70, 72, 23, 75, 10]);
        assert_eq!(blocks[0].data, [&[2u8, 16][..], b"mail.example.com"].concat());
        assert_eq!(blocks[1].data, 11u32.to_le_bytes());
        assert_eq!(blocks[2].data, 1u32.to_le_bytes());
        assert_eq!(blocks[3].data, 2u32.to_le_bytes());
        assert_eq!(&blocks[4].data[..2], &[6, 0]);
        let u: Vec<u16> = blocks[4].data[2..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16(&u[..u.len() - 1]).unwrap(), "ClientAccessServer=mail.example.com,ConnectTime=12/11/2026 9:05:03 AM,ConnectionID=7");
        assert_eq!(blocks[5].data, [13u32.to_le_bytes(), 604_800_000u32.to_le_bytes()].concat());
        assert!(wrap_output(&[]).is_empty());
    }

    #[test]
    fn connection_ids_count_up_from_one() {
        let a = next_connection_id();
        assert_eq!(next_connection_id(), a + 1);
    }

    #[test]
    fn parses_blocks_and_ignores_garbage() {
        assert!(parse(&[]).unwrap().is_empty());
        // Two blocks: type 0x05 with 2 data bytes, type 0x0C empty.
        let payload = vec![6, 0, 1, 0x05, 0xAA, 0xBB, 4, 0, 1, 0x0C];
        let buf = build_chain(&[payload], Encoding::PLAIN).unwrap();
        let blocks = parse(&buf).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!((blocks[0].block_type, blocks[0].data.clone()), (5, vec![0xAA, 0xBB]));
        assert_eq!(blocks[1].block_type, 0x0C);
        // Garbage, truncated blocks and a size smaller than the header do not panic.
        assert!(parse(&[1, 2, 3]).is_err());
        assert!(parse_lenient(&[1, 2, 3]).is_empty());
        let bad = build_chain(&[vec![9, 0, 1, 5, 1]], Encoding::PLAIN).unwrap();
        assert!(parse(&bad).is_err());
        let bad = build_chain(&[vec![2, 0, 1, 5]], Encoding::PLAIN).unwrap();
        assert!(parse(&bad).is_err());
    }
}
