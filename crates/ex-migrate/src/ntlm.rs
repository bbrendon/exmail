//! NTLMv2 client authentication (MS-NLMP) for HTTP: `NTLM <base64>` Type 1 / 2 / 3 messages.
//!
//! No signing, sealing or key exchange is negotiated (HTTP over TLS does not need it). A MIC is not sent;
//! Exchange accepts that (it is what curl does).

use hmac::{Hmac, KeyInit, Mac};
use md4::{Digest, Md4};
use md5::Md5;

const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";

pub const NEGOTIATE_UNICODE: u32 = 0x0000_0001;
pub const REQUEST_TARGET: u32 = 0x0000_0004;
pub const NEGOTIATE_NTLM: u32 = 0x0000_0200;
pub const NEGOTIATE_ALWAYS_SIGN: u32 = 0x0000_8000;
pub const NEGOTIATE_EXTENDED_SESSIONSECURITY: u32 = 0x0008_0000;
pub const NEGOTIATE_TARGET_INFO: u32 = 0x0080_0000;
pub const NEGOTIATE_128: u32 = 0x2000_0000;
pub const NEGOTIATE_56: u32 = 0x8000_0000;

const CLIENT_FLAGS: u32 = NEGOTIATE_UNICODE
    | REQUEST_TARGET
    | NEGOTIATE_NTLM
    | NEGOTIATE_ALWAYS_SIGN
    | NEGOTIATE_EXTENDED_SESSIONSECURITY
    | NEGOTIATE_TARGET_INFO
    | NEGOTIATE_128
    | NEGOTIATE_56;

const AV_EOL: u16 = 0;
const AV_TIMESTAMP: u16 = 7;

#[derive(Debug, thiserror::Error)]
pub enum NtlmError {
    #[error("malformed NTLM challenge message: {0}")]
    Malformed(&'static str),
}

type HmacMd5 = Hmac<Md5>;

fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    let mut m = <HmacMd5 as KeyInit>::new_from_slice(key).expect("HMAC accepts any key length");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

fn utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// `NTOWFv1`: MD4 of the UTF-16LE password.
pub fn nt_hash(password: &str) -> [u8; 16] {
    Md4::digest(utf16le(password)).into()
}

/// `NTOWFv2`: HMAC-MD5 keyed with the NT hash over `UPPER(user) + domain`.
pub fn ntowf_v2(password: &str, user: &str, domain: &str) -> [u8; 16] {
    hmac_md5(&nt_hash(password), &[&utf16le(&(user.to_uppercase() + domain))])
}

/// The pieces of an NTLMv2 response.
#[derive(Debug, PartialEq, Eq)]
pub struct V2Response {
    /// `LmChallengeResponse` (24 bytes).
    pub lm: Vec<u8>,
    /// `NtChallengeResponse` = `NTProofStr` + client blob.
    pub nt: Vec<u8>,
    pub nt_proof: [u8; 16],
    pub session_base_key: [u8; 16],
}

/// Computes the NTLMv2 responses. `time` is the FILETIME (little endian) placed in the blob; `target_info` is
/// the server's AV pair list, copied into the blob verbatim. When the server sent a timestamp the LM response
/// is all zeros (MS-NLMP 3.1.5.1.2).
pub fn v2_response(
    ntowf: &[u8; 16],
    server_challenge: &[u8; 8],
    client_challenge: &[u8; 8],
    time: [u8; 8],
    target_info: &[u8],
    server_sent_timestamp: bool,
) -> V2Response {
    let mut temp = Vec::with_capacity(32 + target_info.len());
    temp.extend_from_slice(&[1, 1, 0, 0, 0, 0, 0, 0]);
    temp.extend_from_slice(&time);
    temp.extend_from_slice(client_challenge);
    temp.extend_from_slice(&[0; 4]);
    temp.extend_from_slice(target_info);
    temp.extend_from_slice(&[0; 4]);
    let nt_proof = hmac_md5(ntowf, &[server_challenge, &temp]);
    let session_base_key = hmac_md5(ntowf, &[&nt_proof]);
    let mut nt = nt_proof.to_vec();
    nt.extend_from_slice(&temp);
    let lm = if server_sent_timestamp {
        vec![0; 24]
    } else {
        let mut lm = hmac_md5(ntowf, &[server_challenge, client_challenge]).to_vec();
        lm.extend_from_slice(client_challenge);
        lm
    };
    V2Response { lm, nt, nt_proof, session_base_key }
}

/// Type 1 (NEGOTIATE) message.
pub fn negotiate_message() -> Vec<u8> {
    let mut m = Vec::with_capacity(32);
    m.extend_from_slice(SIGNATURE);
    m.extend_from_slice(&1u32.to_le_bytes());
    m.extend_from_slice(&CLIENT_FLAGS.to_le_bytes());
    // Empty domain and workstation fields (offset points past the header).
    for _ in 0..2 {
        m.extend_from_slice(&[0, 0, 0, 0]);
        m.extend_from_slice(&32u32.to_le_bytes());
    }
    m
}

/// A parsed Type 2 (CHALLENGE) message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Challenge {
    pub flags: u32,
    pub server_challenge: [u8; 8],
    pub target_info: Vec<u8>,
    /// MsvAvTimestamp (FILETIME bytes), when the server sent one.
    pub timestamp: Option<[u8; 8]>,
}

fn field(msg: &[u8], at: usize) -> Result<&[u8], NtlmError> {
    let b = msg.get(at..at + 8).ok_or(NtlmError::Malformed("short security buffer"))?;
    let len = u16::from_le_bytes([b[0], b[1]]) as usize;
    let off = u32::from_le_bytes([b[4], b[5], b[6], b[7]]) as usize;
    msg.get(off..off.checked_add(len).ok_or(NtlmError::Malformed("offset overflow"))?).ok_or(NtlmError::Malformed("security buffer out of range"))
}

pub fn parse_challenge(msg: &[u8]) -> Result<Challenge, NtlmError> {
    if msg.len() < 32 || &msg[..8] != SIGNATURE {
        return Err(NtlmError::Malformed("bad signature"));
    }
    if u32::from_le_bytes([msg[8], msg[9], msg[10], msg[11]]) != 2 {
        return Err(NtlmError::Malformed("not a Type 2 message"));
    }
    let flags = u32::from_le_bytes([msg[20], msg[21], msg[22], msg[23]]);
    let server_challenge: [u8; 8] = msg[24..32].try_into().expect("8 bytes");
    let target_info = if msg.len() >= 48 { field(msg, 40)?.to_vec() } else { Vec::new() };
    let timestamp = av_pairs(&target_info).find(|(id, _)| *id == AV_TIMESTAMP).and_then(|(_, v)| <[u8; 8]>::try_from(v).ok());
    Ok(Challenge { flags, server_challenge, target_info, timestamp })
}

/// Iterates the (id, value) AV pairs up to the terminator.
fn av_pairs(mut b: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        if b.len() < 4 {
            return None;
        }
        let id = u16::from_le_bytes([b[0], b[1]]);
        let len = u16::from_le_bytes([b[2], b[3]]) as usize;
        if id == AV_EOL || b.len() < 4 + len {
            return None;
        }
        let v = &b[4..4 + len];
        b = &b[4 + len..];
        Some((id, v))
    })
}

/// Current time as a Windows FILETIME (100 ns ticks since 1601).
pub fn filetime_now() -> [u8; 8] {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let ticks = unix.as_secs() * 10_000_000 + u64::from(unix.subsec_nanos()) / 100 + 116_444_736_000_000_000;
    ticks.to_le_bytes()
}

/// Splits `DOMAIN\user` or `user@domain` into `(domain, user)`; the domain is empty when absent.
/// For a UPN the whole `user@domain` is the user name and the domain part is left empty (what Windows does).
pub fn split_account(account: &str) -> (String, String) {
    match account.split_once('\\') {
        Some((d, u)) => (d.to_owned(), u.to_owned()),
        None => (String::new(), account.to_owned()),
    }
}

/// Builds the Type 3 (AUTHENTICATE) message answering `challenge`.
pub fn authenticate_message(
    challenge: &Challenge,
    domain: &str,
    user: &str,
    password: &str,
    workstation: &str,
    client_challenge: [u8; 8],
    time: [u8; 8],
) -> Vec<u8> {
    let ntowf = ntowf_v2(password, user, domain);
    let (time, sent_ts) = match challenge.timestamp {
        Some(t) => (t, true),
        None => (time, false),
    };
    let r = v2_response(&ntowf, &challenge.server_challenge, &client_challenge, time, &challenge.target_info, sent_ts);
    let (d, u, w) = (utf16le(domain), utf16le(user), utf16le(workstation));
    let flags = (challenge.flags & CLIENT_FLAGS) | NEGOTIATE_UNICODE;
    let mut m = Vec::with_capacity(64 + r.lm.len() + r.nt.len() + d.len() + u.len() + w.len());
    m.extend_from_slice(SIGNATURE);
    m.extend_from_slice(&3u32.to_le_bytes());
    let header = 64usize;
    let payload: [&[u8]; 5] = [&r.lm, &r.nt, &d, &u, &w];
    let mut offset = header;
    for p in payload {
        m.extend_from_slice(&(p.len() as u16).to_le_bytes());
        m.extend_from_slice(&(p.len() as u16).to_le_bytes());
        m.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += p.len();
    }
    // EncryptedRandomSessionKey: empty.
    m.extend_from_slice(&[0, 0, 0, 0]);
    m.extend_from_slice(&(offset as u32).to_le_bytes());
    m.extend_from_slice(&flags.to_le_bytes());
    for p in payload {
        m.extend_from_slice(p);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// AV pairs of the MS-NLMP 4.2.4 example: NbDomainName "Domain", NbComputerName "Server".
    fn spec_target_info() -> Vec<u8> {
        hex("02000c00 44006f006d00610069006e00 01000c00 530065007200760065007200")
    }

    #[test]
    fn ms_nlmp_4_2_4_ntlmv2_vectors() {
        // MS-NLMP section 4.2.4: User "User", Domain "Domain", Password "Password".
        assert_eq!(nt_hash("Password"), hex("a4f49c406510bdcab6824ee7c30fd852").as_slice());
        let ntowf = ntowf_v2("Password", "User", "Domain");
        assert_eq!(ntowf, hex("0c868a403bfd7a93a3001ef22ef02e3f").as_slice());
        let target = {
            let mut t = spec_target_info();
            // terminator
            t.extend_from_slice(&[0, 0, 0, 0]);
            t
        };
        let server_challenge: [u8; 8] = hex("0123456789abcdef").try_into().unwrap();
        let client_challenge = [0xaa; 8];
        let r = v2_response(&ntowf, &server_challenge, &client_challenge, [0; 8], &target, false);
        assert_eq!(r.nt_proof, hex("68cd0ab851e51c96aabc927bebef6a1c").as_slice());
        assert_eq!(r.session_base_key, hex("8de40ccadbc14a82f15cb0ad0de95ca3").as_slice());
        assert_eq!(r.lm, hex("86c35097ac9cec102554764a57cccc19 aaaaaaaaaaaaaaaa"));
        // The client blob of the example (the spec's `temp`).
        assert_eq!(&r.nt[16..32], hex("01010000 00000000 00000000 00000000").as_slice());
    }

    #[test]
    fn negotiate_message_layout() {
        let m = negotiate_message();
        assert_eq!(&m[..8], b"NTLMSSP\0");
        assert_eq!(u32::from_le_bytes(m[8..12].try_into().unwrap()), 1);
        assert_eq!(m.len(), 32);
        assert!(u32::from_le_bytes(m[12..16].try_into().unwrap()) & NEGOTIATE_UNICODE != 0);
    }

    /// A Type 2 message as Exchange sends it (shape only): parse, then answer it and re-parse our Type 3.
    #[test]
    fn challenge_round_trip() {
        let mut ti = Vec::new();
        for (id, v) in [(2u16, utf16le("CONTOSO")), (1, utf16le("TEXCH"))] {
            ti.extend_from_slice(&id.to_le_bytes());
            ti.extend_from_slice(&(v.len() as u16).to_le_bytes());
            ti.extend_from_slice(&v);
        }
        ti.extend_from_slice(&7u16.to_le_bytes());
        ti.extend_from_slice(&8u16.to_le_bytes());
        ti.extend_from_slice(&[9, 8, 7, 6, 5, 4, 3, 2]);
        ti.extend_from_slice(&[0, 0, 0, 0]);
        let name = utf16le("CONTOSO");
        let mut msg = Vec::new();
        msg.extend_from_slice(SIGNATURE);
        msg.extend_from_slice(&2u32.to_le_bytes());
        msg.extend_from_slice(&(name.len() as u16).to_le_bytes());
        msg.extend_from_slice(&(name.len() as u16).to_le_bytes());
        msg.extend_from_slice(&56u32.to_le_bytes());
        msg.extend_from_slice(&CLIENT_FLAGS.to_le_bytes());
        msg.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        msg.extend_from_slice(&[0; 8]);
        msg.extend_from_slice(&(ti.len() as u16).to_le_bytes());
        msg.extend_from_slice(&(ti.len() as u16).to_le_bytes());
        msg.extend_from_slice(&((56 + name.len()) as u32).to_le_bytes());
        msg.extend_from_slice(&[0; 8]);
        msg.extend_from_slice(&name);
        msg.extend_from_slice(&ti);
        let c = parse_challenge(&msg).unwrap();
        assert_eq!(c.server_challenge, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(c.timestamp, Some([9, 8, 7, 6, 5, 4, 3, 2]));
        assert_eq!(c.target_info, ti);
        let t3 = authenticate_message(&c, "CONTOSO", "svc-rea", "pw", "WS", [7; 8], [0; 8]);
        assert_eq!(&t3[..8], SIGNATURE);
        assert_eq!(u32::from_le_bytes(t3[8..12].try_into().unwrap()), 3);
        // Domain, user and workstation come back out of their buffers.
        assert_eq!(field(&t3, 28).unwrap(), utf16le("CONTOSO").as_slice());
        assert_eq!(field(&t3, 36).unwrap(), utf16le("svc-rea").as_slice());
        assert_eq!(field(&t3, 44).unwrap(), utf16le("WS").as_slice());
        // Server sent a timestamp: the LM response is zeros and the blob carries that timestamp.
        assert_eq!(field(&t3, 12).unwrap(), &[0; 24]);
        let nt = field(&t3, 20).unwrap();
        assert_eq!(&nt[24..32], &[9, 8, 7, 6, 5, 4, 3, 2]);
        let ntowf = ntowf_v2("pw", "svc-rea", "CONTOSO");
        let again = v2_response(&ntowf, &c.server_challenge, &[7; 8], [9, 8, 7, 6, 5, 4, 3, 2], &c.target_info, true);
        assert_eq!(nt, again.nt.as_slice());
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_challenge(b"short").is_err());
        let mut m = vec![0u8; 48];
        m[..8].copy_from_slice(SIGNATURE);
        m[8] = 3;
        assert!(parse_challenge(&m).is_err());
        m[8] = 2;
        // target info buffer pointing outside the message
        m[40] = 8;
        m[44] = 200;
        assert!(parse_challenge(&m).is_err());
    }

    #[test]
    fn account_splitting() {
        assert_eq!(split_account("CONTOSO\\svc-rea"), ("CONTOSO".into(), "svc-rea".into()));
        assert_eq!(split_account("svc@contoso.com"), (String::new(), "svc@contoso.com".into()));
    }
}
