//! NTLM (MS-NLMP) server side: Type 1 -> Type 2 challenge, Type 3 verification for NTLMv2 only.
//!
//! Pure functions, no I/O and no shared state: the HTTP layer keeps the [`Challenge`] per connection (IIS binds
//! the NTLM handshake to the TCP connection). Exchange's front end gets NTLM from IIS Windows Authentication
//! (HTTP.sys / SSPI); this reproduces what a Windows Server with LmCompatibilityLevel 5 answers on the wire:
//! LM and NTLMv1 responses are refused, the Type 2 carries a timestamp and the Windows target information, and a
//! Type 3 MIC is checked when the client declares one (MsvAvFlags bit 0x2 in its own NTLMv2 blob).
//!
//! Secrets (NT hash, session keys) are never put in error values or logs.

use hmac::{Hmac, KeyInit, Mac};
use md4::Md4;
use md5::{Digest, Md5};
use subtle::ConstantTimeEq;

pub const SIGNATURE: &[u8; 8] = b"NTLMSSP\0";

/// Largest NTLM message accepted (a Type 3 is a few hundred bytes; Windows sends at most a few KB).
pub const MAX_MESSAGE: usize = 16 * 1024;

/// Negotiate flags (MS-NLMP 2.2.2.5).
pub mod flags {
    pub const UNICODE: u32 = 0x1;
    pub const OEM: u32 = 0x2;
    pub const REQUEST_TARGET: u32 = 0x4;
    pub const SIGN: u32 = 0x10;
    pub const SEAL: u32 = 0x20;
    pub const NTLM: u32 = 0x200;
    pub const ALWAYS_SIGN: u32 = 0x8000;
    pub const TARGET_TYPE_DOMAIN: u32 = 0x1_0000;
    pub const EXTENDED_SESSIONSECURITY: u32 = 0x8_0000;
    pub const TARGET_INFO: u32 = 0x80_0000;
    pub const VERSION: u32 = 0x200_0000;
    pub const BITS_128: u32 = 0x2000_0000;
    pub const KEY_EXCH: u32 = 0x4000_0000;
    pub const BITS_56: u32 = 0x8000_0000;
}

/// AV pair ids (MS-NLMP 2.2.2.1).
mod av {
    pub const EOL: u16 = 0;
    pub const NB_COMPUTER: u16 = 1;
    pub const NB_DOMAIN: u16 = 2;
    pub const DNS_COMPUTER: u16 = 3;
    pub const DNS_DOMAIN: u16 = 4;
    pub const DNS_TREE: u16 = 5;
    pub const FLAGS: u16 = 6;
    pub const TIMESTAMP: u16 = 7;
    pub const FLAG_MIC: u32 = 0x2;
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum NtlmError {
    #[error("not an NTLM message")]
    NotNtlm,
    #[error("malformed NTLM message: {0}")]
    Malformed(&'static str),
    #[error("NTLM message too large")]
    TooLarge,
    #[error("LM and NTLMv1 responses are not accepted")]
    LegacyResponse,
    #[error("NTLM proof does not match")]
    BadProof,
    #[error("NTLM message integrity code does not match")]
    BadMic,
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

/// NTOWFv1: the NT hash, MD4 of the UTF-16LE password (MS-NLMP 3.3.1).
pub fn nt_hash(password: &str) -> [u8; 16] {
    Md4::digest(utf16le(password)).into()
}

/// NTOWFv2: HMAC-MD5 keyed with the NT hash over UTF-16LE(UPPER(user) + domain) (MS-NLMP 3.3.2). `user` and
/// `domain` are exactly the strings of the Type 3 message.
pub fn ntowf_v2(nt_hash: &[u8; 16], user: &str, domain: &str) -> [u8; 16] {
    hmac_md5(nt_hash, &[&utf16le(&(user.to_uppercase() + domain))])
}

/// RC4 (needed for KEY_EXCH and the sealed checksum of a signature; MS-NLMP 3.4.5).
struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    fn new(key: &[u8]) -> Self {
        let mut s = [0u8; 256];
        for (i, b) in s.iter_mut().enumerate() {
            *b = i as u8;
        }
        let mut j = 0u8;
        if !key.is_empty() {
            for i in 0..256 {
                j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
                s.swap(i, j as usize);
            }
        }
        Self { s, i: 0, j: 0 }
    }

    fn apply(&mut self, data: &mut [u8]) {
        for b in data {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[self.i as usize]);
            self.s.swap(self.i as usize, self.j as usize);
            let k = self.s[self.s[self.i as usize].wrapping_add(self.s[self.j as usize]) as usize];
            *b ^= k;
        }
    }
}

// ------------------------------------------------------------------------------------------------ Type 1 / 2

/// The names the Type 2 presents as the server's identity (target information).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerNames {
    /// NetBIOS computer name, upper case (`TEXCH`).
    pub nb_computer: String,
    /// NetBIOS domain name, upper case (`CONTOSO`).
    pub nb_domain: String,
    /// DNS host name (`texch.contoso.com`).
    pub dns_computer: String,
    /// DNS domain name (`contoso.com`).
    pub dns_domain: String,
}

impl ServerNames {
    /// From the configured host name and accepted domains, the way the rest of exmail names them: the machine
    /// name is the first label of the host name (`X-FEServer`), the NetBIOS domain the first label of the first
    /// accepted domain (`CONTOSO\alias` in the permission cmdlets).
    pub fn from_config(hostname: &str, domains: &[String]) -> Self {
        let label = |s: &str| s.split('.').next().unwrap_or(s).to_ascii_uppercase();
        let dns_domain = domains
            .first()
            .cloned()
            .or_else(|| hostname.split_once('.').map(|(_, d)| d.to_owned()))
            .unwrap_or_else(|| hostname.to_owned());
        Self {
            nb_computer: label(hostname),
            nb_domain: label(&dns_domain),
            dns_computer: hostname.to_owned(),
            dns_domain,
        }
    }

    /// Whether a Type 3 domain field names this server's domain or machine (empty and `.` mean "local").
    pub fn is_own_domain(&self, domain: &str) -> bool {
        let d = domain.trim();
        d.is_empty()
            || d == "."
            || [
                &self.nb_domain,
                &self.nb_computer,
                &self.dns_domain,
                &self.dns_computer,
            ]
            .iter()
            .any(|n| n.eq_ignore_ascii_case(d))
    }
}

/// One issued challenge: kept per connection until a Type 3 arrives (single use).
#[derive(Debug, Clone)]
pub struct Challenge {
    pub type1: Vec<u8>,
    pub type2: Vec<u8>,
    pub server_challenge: [u8; 8],
    /// Flags negotiated in the Type 2.
    pub flags: u32,
}

/// The flags of a Type 1 message.
pub fn parse_negotiate(msg: &[u8]) -> Result<u32, NtlmError> {
    check_header(msg, 1)?;
    if msg.len() < 16 {
        return Err(NtlmError::Malformed("Type 1 too short"));
    }
    Ok(u32::from_le_bytes(
        msg[12..16].try_into().expect("length checked"),
    ))
}

fn check_header(msg: &[u8], ty: u32) -> Result<(), NtlmError> {
    if msg.len() > MAX_MESSAGE {
        return Err(NtlmError::TooLarge);
    }
    if msg.len() < 12 || &msg[..8] != SIGNATURE {
        return Err(NtlmError::NotNtlm);
    }
    if u32::from_le_bytes(msg[8..12].try_into().expect("length checked")) != ty {
        return Err(NtlmError::Malformed("unexpected message type"));
    }
    Ok(())
}

/// Windows time now as a FILETIME (100 ns ticks since 1601).
pub fn filetime_now() -> u64 {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs() + 11_644_473_600) * 10_000_000 + u64::from(d.subsec_nanos() / 100)
}

fn av_pair(out: &mut Vec<u8>, id: u16, value: &[u8]) {
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&(value.len() as u16).to_le_bytes());
    out.extend_from_slice(value);
}

/// Builds the Type 2 for a Type 1 with a fresh random server challenge.
pub fn challenge(names: &ServerNames, type1: &[u8]) -> Result<Challenge, NtlmError> {
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).expect("OS random source");
    challenge_with(names, type1, nonce, filetime_now())
}

/// [`challenge`] with the nonce and timestamp given (tests).
///
/// Shape of a Windows Server (domain member) Type 2: TargetName is the NetBIOS domain with TARGET_TYPE_DOMAIN,
/// the Version struct names Windows 10.0 build 17763 (Server 2019) NTLM revision 15, and the target
/// information lists NetBIOS domain, NetBIOS computer, DNS domain, DNS computer, DNS tree and the timestamp.
/// The flag set is what the client asked for, restricted to what a server grants, plus the always-on ones.
pub fn challenge_with(
    names: &ServerNames,
    type1: &[u8],
    server_challenge: [u8; 8],
    time: u64,
) -> Result<Challenge, NtlmError> {
    let client = parse_negotiate(type1)?;
    use flags::*;
    let mut f = (client
        & (UNICODE
            | OEM
            | SIGN
            | SEAL
            | ALWAYS_SIGN
            | EXTENDED_SESSIONSECURITY
            | BITS_128
            | KEY_EXCH
            | BITS_56))
        | REQUEST_TARGET
        | NTLM
        | TARGET_INFO
        | VERSION
        | TARGET_TYPE_DOMAIN;
    // Unicode wins when both are offered; none offered means unicode.
    if f & UNICODE != 0 || f & OEM == 0 {
        f = (f & !OEM) | UNICODE;
    }
    // KEY_EXCH only makes sense with signing or sealing (MS-NLMP 2.2.2.5).
    if f & (SIGN | SEAL) == 0 {
        f &= !KEY_EXCH;
    }
    let name = |s: &str| {
        if f & UNICODE != 0 {
            utf16le(s)
        } else {
            s.bytes().collect()
        }
    };
    let target_name = name(&names.nb_domain);
    let mut info = Vec::new();
    av_pair(&mut info, av::NB_DOMAIN, &utf16le(&names.nb_domain));
    av_pair(&mut info, av::NB_COMPUTER, &utf16le(&names.nb_computer));
    av_pair(&mut info, av::DNS_DOMAIN, &utf16le(&names.dns_domain));
    av_pair(&mut info, av::DNS_COMPUTER, &utf16le(&names.dns_computer));
    av_pair(&mut info, av::DNS_TREE, &utf16le(&names.dns_domain));
    av_pair(&mut info, av::TIMESTAMP, &time.to_le_bytes());
    av_pair(&mut info, av::EOL, &[]);

    const PAYLOAD: u32 = 56;
    let mut m = Vec::with_capacity(PAYLOAD as usize + target_name.len() + info.len());
    m.extend_from_slice(SIGNATURE);
    m.extend_from_slice(&2u32.to_le_bytes());
    m.extend_from_slice(&(target_name.len() as u16).to_le_bytes());
    m.extend_from_slice(&(target_name.len() as u16).to_le_bytes());
    m.extend_from_slice(&PAYLOAD.to_le_bytes());
    m.extend_from_slice(&f.to_le_bytes());
    m.extend_from_slice(&server_challenge);
    m.extend_from_slice(&[0; 8]);
    m.extend_from_slice(&(info.len() as u16).to_le_bytes());
    m.extend_from_slice(&(info.len() as u16).to_le_bytes());
    m.extend_from_slice(&(PAYLOAD + target_name.len() as u32).to_le_bytes());
    m.extend_from_slice(&[10, 0, 0x63, 0x45, 0, 0, 0, 15]);
    m.extend_from_slice(&target_name);
    m.extend_from_slice(&info);
    Ok(Challenge {
        type1: type1.to_vec(),
        type2: m,
        server_challenge,
        flags: f,
    })
}

// ------------------------------------------------------------------------------------------------ Type 3

/// A parsed Type 3 (AUTHENTICATE) message. Strings are decoded; responses are raw.
#[derive(Debug, Clone)]
pub struct Authenticate {
    pub user: String,
    pub domain: String,
    pub workstation: String,
    pub lm_response: Vec<u8>,
    pub nt_response: Vec<u8>,
    pub encrypted_session_key: Vec<u8>,
    pub flags: u32,
    /// The lowest offset any non-empty payload starts at: where the header (with Version and MIC) ends.
    payload_start: usize,
}

fn buffer(msg: &[u8], at: usize) -> Result<&[u8], NtlmError> {
    let len = u16::from_le_bytes(msg[at..at + 2].try_into().expect("in range")) as usize;
    let off = u32::from_le_bytes(msg[at + 4..at + 8].try_into().expect("in range")) as usize;
    if len == 0 {
        return Ok(&[]);
    }
    off.checked_add(len)
        .and_then(|end| msg.get(off..end))
        .ok_or(NtlmError::Malformed("security buffer outside the message"))
}

fn offset_of(msg: &[u8], at: usize) -> Option<usize> {
    let len = u16::from_le_bytes(msg[at..at + 2].try_into().expect("in range"));
    (len > 0)
        .then(|| u32::from_le_bytes(msg[at + 4..at + 8].try_into().expect("in range")) as usize)
}

fn decode(raw: &[u8], unicode: bool) -> Result<String, NtlmError> {
    if unicode {
        if !raw.len().is_multiple_of(2) {
            return Err(NtlmError::Malformed("odd UTF-16 length"));
        }
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16(&units).map_err(|_| NtlmError::Malformed("bad UTF-16"))
    } else {
        // OEM code page: treat as Latin-1.
        Ok(raw.iter().map(|&b| char::from(b)).collect())
    }
}

/// Parses a Type 3 message. Offsets are absolute, so the optional Version struct and MIC do not move the
/// payloads; they only matter for locating the MIC, which [`verify`] derives from [`Authenticate::payload_start`].
pub fn parse_authenticate(msg: &[u8]) -> Result<Authenticate, NtlmError> {
    check_header(msg, 3)?;
    if msg.len() < 64 {
        return Err(NtlmError::Malformed("Type 3 too short"));
    }
    let flags = u32::from_le_bytes(msg[60..64].try_into().expect("length checked"));
    let unicode = flags & flags::UNICODE != 0;
    let payload_start = [12, 20, 28, 36, 44, 52]
        .iter()
        .filter_map(|&at| offset_of(msg, at))
        .min()
        .unwrap_or(msg.len());
    Ok(Authenticate {
        lm_response: buffer(msg, 12)?.to_vec(),
        nt_response: buffer(msg, 20)?.to_vec(),
        domain: decode(buffer(msg, 28)?, unicode)?,
        user: decode(buffer(msg, 36)?, unicode)?,
        workstation: decode(buffer(msg, 44)?, unicode)?,
        encrypted_session_key: buffer(msg, 52)?.to_vec(),
        flags,
        payload_start,
    })
}

/// A verified authentication: the keys the connection could sign with.
pub struct Session {
    exported_session_key: [u8; 16],
    pub flags: u32,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("flags", &self.flags)
            .finish_non_exhaustive()
    }
}

/// The AV pairs of an NTLMv2 blob's target information (after the 28-byte fixed part), bounded.
fn blob_flags(info: &[u8]) -> Result<u32, NtlmError> {
    let mut rest = info;
    let mut out = 0;
    loop {
        if rest.len() < 4 {
            return Err(NtlmError::Malformed("target information not terminated"));
        }
        let id = u16::from_le_bytes([rest[0], rest[1]]);
        let len = u16::from_le_bytes([rest[2], rest[3]]) as usize;
        let value = rest.get(4..4 + len).ok_or(NtlmError::Malformed(
            "target information value outside the blob",
        ))?;
        match id {
            av::EOL => return Ok(out),
            av::FLAGS if len == 4 => {
                out = u32::from_le_bytes(value.try_into().expect("length checked"))
            }
            _ => {}
        }
        rest = &rest[4 + len..];
    }
}

/// Verifies a Type 3 against the issued challenge and the user's NT hash (MS-NLMP 3.2.5.1.2, NTLMv2 only).
///
/// `user` and `domain` for NTOWFv2 are the Type 3 strings verbatim: the client computed its key over exactly
/// what it sent, whatever form the user typed (`user`, `DOMAIN\user`, `user@domain`).
pub fn verify(
    ch: &Challenge,
    type3: &[u8],
    t3: &Authenticate,
    nt_hash: &[u8; 16],
) -> Result<Session, NtlmError> {
    // A Type 3 without the UNICODE flag carries its user and domain in the OEM code page (curl answers an
    // OEM-only Type 2 that way) and still computes NTOWFv2 over their UTF-16 text, which `parse_authenticate`
    // already decoded: nothing to refuse here (found with curl --ntlm against the real server).
    let nt = &t3.nt_response;
    // 24 bytes is an NTLMv1 response; shorter or without a blob is not NTLMv2 either.
    if nt.len() < 16 + 28 + 4 {
        return Err(NtlmError::LegacyResponse);
    }
    let blob = &nt[16..];
    if blob[0] != 1 || blob[1] != 1 {
        return Err(NtlmError::LegacyResponse);
    }
    let key = ntowf_v2(nt_hash, &t3.user, &t3.domain);
    let proof = hmac_md5(&key, &[&ch.server_challenge, blob]);
    if !bool::from(proof[..].ct_eq(&nt[..16])) {
        return Err(NtlmError::BadProof);
    }
    // The LM response is LMv2 (or zeros when the client sent a timestamp), never an LM/NTLMv1 one. It cannot
    // authenticate by itself; a response that is neither is refused like Windows with level 5.
    let lm = &t3.lm_response;
    if !lm.is_empty() {
        let client_challenge = &blob[16..24];
        let mut want = hmac_md5(&key, &[&ch.server_challenge, client_challenge]).to_vec();
        want.extend_from_slice(client_challenge);
        let valid = lm.len() == 24 && bool::from(lm[..].ct_eq(&want[..]));
        if !valid && !lm.iter().all(|&b| b == 0) {
            return Err(NtlmError::LegacyResponse);
        }
    }
    let base_key = hmac_md5(&key, &[&proof]);
    let exported = if t3.flags & flags::KEY_EXCH != 0 && !t3.encrypted_session_key.is_empty() {
        let mut k: [u8; 16] = t3
            .encrypted_session_key
            .as_slice()
            .try_into()
            .map_err(|_| NtlmError::Malformed("session key length"))?;
        Rc4::new(&base_key).apply(&mut k);
        k
    } else {
        // KEY_EXCH echoed without an encrypted key (curl): the session base key stands.
        base_key
    };
    // MIC (MS-NLMP 2.2.1.3): present when the client says so in its own blob; it follows the Version struct.
    // The flag does not tell whether the struct is there: curl sets VERSION and omits it, MailCraft clears
    // VERSION and writes it as zeros. The payload offsets do (>= 72 + 16 with it).
    let declared = blob_flags(&blob[28..])? & av::FLAG_MIC != 0;
    if declared {
        let at = if t3.payload_start >= 72 + 16 {
            72
        } else {
            64
        };
        if t3.payload_start < at + 16 || type3.len() < at + 16 {
            return Err(NtlmError::BadMic);
        }
        let mut zeroed = type3.to_vec();
        zeroed[at..at + 16].fill(0);
        let mic = hmac_md5(&exported, &[&ch.type1, &ch.type2, &zeroed]);
        if !bool::from(mic[..].ct_eq(&type3[at..at + 16])) {
            return Err(NtlmError::BadMic);
        }
    }
    Ok(Session {
        exported_session_key: exported,
        flags: t3.flags,
    })
}

impl Session {
    /// The NTLM signature (MS-NLMP 3.4.4.2, extended session security, sequence number 0) of `data` as the
    /// server sends it (`to_client = true`) or as the client sends it. `None` without extended session security.
    /// Used for the SPNEGO mechListMIC (MS-SPNG 3.1.5.1).
    pub fn mic(&self, to_client: bool, data: &[u8]) -> Option<[u8; 16]> {
        if self.flags & flags::EXTENDED_SESSIONSECURITY == 0 {
            return None;
        }
        let (sign_magic, seal_magic): (&[u8], &[u8]) = if to_client {
            (
                b"session key to server-to-client signing key magic constant\0",
                b"session key to server-to-client sealing key magic constant\0",
            )
        } else {
            (
                b"session key to client-to-server signing key magic constant\0",
                b"session key to client-to-server sealing key magic constant\0",
            )
        };
        let md5 = |parts: &[&[u8]]| -> [u8; 16] {
            let mut h = Md5::new();
            for p in parts {
                h.update(p);
            }
            h.finalize().into()
        };
        let sign_key = md5(&[&self.exported_session_key, sign_magic]);
        let mut checksum: [u8; 8] = hmac_md5(&sign_key, &[&0u32.to_le_bytes(), data])[..8]
            .try_into()
            .expect("8 of 16");
        if self.flags & flags::KEY_EXCH != 0 {
            let n = if self.flags & flags::BITS_128 != 0 {
                16
            } else if self.flags & flags::BITS_56 != 0 {
                7
            } else {
                5
            };
            let seal_key = md5(&[&self.exported_session_key[..n], seal_magic]);
            Rc4::new(&seal_key).apply(&mut checksum);
        }
        let mut sig = [0u8; 16];
        sig[..4].copy_from_slice(&1u32.to_le_bytes());
        sig[4..12].copy_from_slice(&checksum);
        Some(sig)
    }
}

// ------------------------------------------------------------------------------------------------ client side

/// The client half of NTLMv2, for tests (and the migration tool's own copy elsewhere): builds a Type 1 and the
/// Type 3 answering a Type 2.
#[doc(hidden)]
pub mod client {
    use super::*;

    /// A Type 1 with the flags a Windows client sends.
    pub fn negotiate(flags: u32) -> Vec<u8> {
        let mut m = Vec::new();
        m.extend_from_slice(SIGNATURE);
        m.extend_from_slice(&1u32.to_le_bytes());
        m.extend_from_slice(&flags.to_le_bytes());
        m.extend_from_slice(&[0, 0, 0, 0, 32, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0, 0]);
        m
    }

    pub struct Options<'a> {
        pub user: &'a str,
        pub domain: &'a str,
        pub password: &'a str,
        pub workstation: &'a str,
        pub client_challenge: [u8; 8],
        /// Send a MIC (and declare it in the blob).
        pub mic: bool,
        /// Put a Version struct in the header.
        pub version: bool,
        /// Send LM as 24 zero bytes (as with a timestamp) instead of LMv2.
        pub zero_lm: bool,
        pub key_exch: bool,
        /// The Type 1 this answers (the MIC covers it).
        pub type1: &'a [u8],
    }

    /// Computes the Type 3 for `type2`. Returns the message and the exported session key.
    pub fn authenticate(type2: &[u8], o: &Options) -> (Vec<u8>, [u8; 16]) {
        let server_challenge: [u8; 8] = type2[24..32].try_into().expect("Type 2");
        let flags = u32::from_le_bytes(type2[20..24].try_into().expect("Type 2"));
        let ti_len = u16::from_le_bytes(type2[40..42].try_into().expect("Type 2")) as usize;
        let ti_off = u32::from_le_bytes(type2[44..48].try_into().expect("Type 2")) as usize;
        let info = &type2[ti_off..ti_off + ti_len];
        // Server timestamp, if any, goes into the blob.
        let mut time = [0u8; 8];
        let mut rest = info;
        while rest.len() >= 4 {
            let id = u16::from_le_bytes([rest[0], rest[1]]);
            let len = u16::from_le_bytes([rest[2], rest[3]]) as usize;
            if id == av::TIMESTAMP {
                time.copy_from_slice(&rest[4..12]);
            }
            if id == av::EOL {
                break;
            }
            rest = &rest[4 + len..];
        }
        // Blob: the server's target info (minus EOL) plus MsvAvFlags when a MIC is sent, then EOL.
        let mut tinfo = info[..info.len() - 4].to_vec();
        if o.mic {
            av_pair(&mut tinfo, av::FLAGS, &av::FLAG_MIC.to_le_bytes());
        }
        av_pair(&mut tinfo, av::EOL, &[]);
        let mut temp = vec![1, 1, 0, 0, 0, 0, 0, 0];
        temp.extend_from_slice(&time);
        temp.extend_from_slice(&o.client_challenge);
        temp.extend_from_slice(&[0; 4]);
        temp.extend_from_slice(&tinfo);
        temp.extend_from_slice(&[0; 4]);
        let key = ntowf_v2(&nt_hash(o.password), o.user, o.domain);
        let proof = hmac_md5(&key, &[&server_challenge, &temp]);
        let base_key = hmac_md5(&key, &[&proof]);
        let mut nt = proof.to_vec();
        nt.extend_from_slice(&temp);
        let lm = if o.zero_lm {
            vec![0; 24]
        } else {
            let mut l = hmac_md5(&key, &[&server_challenge, &o.client_challenge]).to_vec();
            l.extend_from_slice(&o.client_challenge);
            l
        };
        let (exported, esk) = if o.key_exch {
            let random = [0x55u8; 16];
            let mut enc = random;
            Rc4::new(&base_key).apply(&mut enc);
            (random, enc.to_vec())
        } else {
            (base_key, Vec::new())
        };
        let mut f = flags
            & (flags::UNICODE
                | flags::OEM
                | flags::SIGN
                | flags::SEAL
                | flags::EXTENDED_SESSIONSECURITY
                | flags::BITS_128
                | flags::BITS_56
                | flags::KEY_EXCH);
        f |= flags::NTLM | flags::REQUEST_TARGET | flags::ALWAYS_SIGN | flags::TARGET_INFO;
        if o.version {
            f |= flags::VERSION;
        }
        // Names in the negotiated encoding: OEM (ASCII) when the Type 2 did not grant Unicode, like curl.
        let text = |s: &str| {
            if f & flags::UNICODE != 0 {
                utf16le(s)
            } else {
                s.bytes().collect()
            }
        };
        let fields: Vec<Vec<u8>> = vec![
            lm,
            nt,
            text(o.domain),
            text(o.user),
            text(o.workstation),
            esk,
        ];
        let header = 64 + if o.version { 8 } else { 0 } + if o.mic { 16 } else { 0 };
        let mut m = Vec::new();
        m.extend_from_slice(SIGNATURE);
        m.extend_from_slice(&3u32.to_le_bytes());
        let mut off = header;
        for p in &fields {
            m.extend_from_slice(&(p.len() as u16).to_le_bytes());
            m.extend_from_slice(&(p.len() as u16).to_le_bytes());
            m.extend_from_slice(&(off as u32).to_le_bytes());
            off += p.len();
        }
        m.extend_from_slice(&f.to_le_bytes());
        if o.version {
            m.extend_from_slice(&[10, 0, 0x63, 0x45, 0, 0, 0, 15]);
        }
        let mic_at = m.len();
        if o.mic {
            m.extend_from_slice(&[0; 16]);
        }
        for p in &fields {
            m.extend_from_slice(p);
        }
        if o.mic {
            let mic = hmac_md5(&exported, &[o.type1, type2, &m]);
            m[mic_at..mic_at + 16].copy_from_slice(&mic);
        }
        (m, exported)
    }
}

#[cfg(test)]
mod tests;
