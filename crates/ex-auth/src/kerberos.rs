//! Kerberos v5 acceptor for HTTP `Negotiate` (RFC 4120 AP exchange, RFC 4121 GSS framing, RFC 4178 SPNEGO), the
//! part IIS Windows authentication plays on a domain member: a client presents a service ticket for
//! `HTTP/<host>` and the server proves it holds the service key by answering with an AP-REP (mutual
//! authentication). The service key comes from a keytab (`ktpass` for the AD service account that owns the SPNs).
//!
//! Checks, in the order of RFC 4120 3.2.3 (`krb_rd_req`): ticket version, ticket realm, service principal,
//! ticket decrypted with the keytab key of the ticket's kvno and etype (AES128/256-CTS-HMAC-SHA1-96), client
//! realm, ticket flags (INVALID), ticket lifetime, authenticator decrypted with the session key, its client
//! name equals the ticket's, clock skew of the authenticator, replay cache.
//!
//! Not done: the PAC (authorization data) is not read or verified. The identity is the client principal of
//! the ticket, which only the KDC can have put there (the ticket is sealed with our service key); the mailbox
//! is found by name (see [`account_for`]), so group SIDs are not needed. RC4-HMAC and DES keys are not
//! supported (enable AES on the service account), cross-realm tickets are refused, channel bindings of the
//! authenticator checksum are not enforced and no per-message GSS protection (wrap/MIC) is offered: HTTP
//! Negotiate does not use it.
//!
//! Client input is untrusted: sizes are bounded by the data (nothing is allocated from a client-supplied
//! length), the ASN.1 decoder only reads what the token holds, and no failure panics. Key material and
//! tickets are never logged.

use crate::{
    AuthError,
    spnego::{der, tlv},
};
use ex_core::config::Kerberos as Config;
use picky_asn1::{
    bit_string::BitString,
    date::Date,
    restricted_string::Ia5String,
    wrapper::{
        Asn1SequenceOf, BitStringAsn1, ExplicitContextTag0, ExplicitContextTag1, ExplicitContextTag2, ExplicitContextTag3,
        GeneralStringAsn1, GeneralizedTimeAsn1, IntegerAsn1, OctetStringAsn1, Optional,
    },
};
use picky_asn1_der::application_tag::ApplicationTag;
use picky_krb::{
    constants::key_usages::{AP_REP_ENC, AP_REQ_AUTHENTICATOR, TICKET_REP},
    crypto::CipherSuite,
    data_types::{Authenticator, EncApRepPart, EncApRepPartInner, EncTicketPart},
    messages::{ApRep, ApRepInner, ApReq},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// DER content of the Kerberos 5 mechanism OID 1.2.840.113554.1.2.2.
pub const OID_KRB5: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x12, 0x01, 0x02, 0x02];
/// DER content of Microsoft's Kerberos OID 1.2.840.48018.1.2.2 (MS-SPNG: what Windows clients list first).
pub const OID_MS_KRB5: &[u8] = &[0x2A, 0x86, 0x48, 0x82, 0xF7, 0x12, 0x01, 0x02, 0x02];

/// RFC 4121 4.1 token ids.
pub const TOK_AP_REQ: [u8; 2] = [0x01, 0x00];
pub const TOK_AP_REP: [u8; 2] = [0x02, 0x00];

/// The clock skew Kerberos allows (RFC 4120 default; AD's maximum tolerance).
pub const MAX_SKEW: i64 = 300;
/// Longest keytab file read.
const MAX_KEYTAB: u64 = 1 << 20;
/// Most authenticators remembered; beyond this an authentication is refused rather than the cache grown.
const MAX_REPLAY: usize = 100_000;

pub fn is_krb5_oid(oid: &[u8]) -> bool {
    oid == OID_KRB5 || oid == OID_MS_KRB5
}

/// Wraps a Kerberos message in the GSS-API InitialContextToken framing of RFC 4121 4.1:
/// `[APPLICATION 0] { OID, token id, message }`.
pub fn wrap_gss(oid: &[u8], tok_id: [u8; 2], msg: &[u8]) -> Vec<u8> {
    let mut inner = der(0x06, oid);
    inner.extend_from_slice(&tok_id);
    inner.extend_from_slice(msg);
    der(0x60, &inner)
}

/// Splits a GSS-API Kerberos token into its mechanism OID, token id and Kerberos message.
pub fn unwrap_gss(data: &[u8]) -> Option<(&[u8], [u8; 2], &[u8])> {
    let t = tlv(data)?;
    if t.tag != 0x60 || !t.rest.is_empty() {
        return None;
    }
    let oid = tlv(t.content)?;
    if oid.tag != 0x06 || !is_krb5_oid(oid.content) {
        return None;
    }
    let id = oid.rest.get(..2)?;
    Some((oid.content, [id[0], id[1]], &oid.rest[2..]))
}

/// Why a ticket was refused. Texts carry no key material or ticket contents.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KrbError {
    #[error("malformed AP-REQ")]
    Malformed,
    #[error("unsupported encryption type {0}")]
    Etype(i64),
    #[error("ticket for another realm")]
    Realm,
    #[error("ticket for service {0}, which is not configured")]
    Service(String),
    #[error("no key for the ticket (kvno {0}, etype {1})")]
    NoKey(i64, i64),
    #[error("ticket or authenticator does not decrypt")]
    Decrypt,
    #[error("client name differs between ticket and authenticator")]
    NameMismatch,
    #[error("ticket not valid yet or flagged invalid")]
    NotYetValid,
    #[error("ticket expired")]
    Expired,
    #[error("clock skew too great")]
    Skew,
    #[error("authenticator replayed")]
    Replay,
    #[error("unsupported client principal")]
    Principal,
}

/// A service key from the keytab.
#[derive(Clone)]
struct KeyEntry {
    kvno: u32,
    etype: i64,
    key: Vec<u8>,
}

impl std::fmt::Debug for KeyEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KeyEntry {{ kvno: {}, etype: {}, key: <redacted> }}", self.kvno, self.etype)
    }
}

/// The keys of a keytab file (the principal names are not kept: the accepted service names are configured).
#[derive(Debug, Clone, Default)]
pub struct Keytab {
    entries: Vec<KeyEntry>,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = b;
        Some(a)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

impl Keytab {
    /// Parses the MIT keytab format version 2 (`05 02`, big endian): records of a signed length (negative =
    /// a hole) holding principal, timestamp, key version, key type and key, with an optional 32 bit key
    /// version after the key. Entries of unsupported key types are skipped.
    pub fn parse(data: &[u8]) -> Result<Keytab, &'static str> {
        let mut r = Reader(data);
        if r.u8() != Some(5) || r.u8() != Some(2) {
            return Err("not a version 2 keytab");
        }
        let mut entries = Vec::new();
        while !r.0.is_empty() {
            let Some(size) = r.u32().map(|s| s as i32) else { return Err("truncated keytab") };
            if size < 0 {
                if r.take(size.unsigned_abs() as usize).is_none() {
                    return Err("truncated keytab");
                }
                continue;
            }
            let Some(rec) = r.take(size as usize) else { return Err("truncated keytab") };
            if let Some(e) = Self::record(rec) {
                entries.push(e);
            }
        }
        Ok(Keytab { entries })
    }

    fn record(rec: &[u8]) -> Option<KeyEntry> {
        let mut r = Reader(rec);
        let components = r.u16()?;
        for _ in 0..=components {
            let n = usize::from(r.u16()?);
            r.take(n)?;
        }
        r.u32()?; // name type
        r.u32()?; // timestamp
        let vno8 = u32::from(r.u8()?);
        let etype = i64::from(r.u16()?);
        let klen = usize::from(r.u16()?);
        let key = r.take(klen)?.to_vec();
        // A 32 bit key version after the key supersedes the 8 bit one.
        let kvno = r.u32().filter(|v| *v != 0).unwrap_or(vno8);
        matches!(etype, 17 | 18).then_some(KeyEntry { kvno, etype, key })
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Keys for a ticket's key version and etype. A keytab holds the version modulo 256 in its 8 bit field
    /// when it is larger, and tickets carry the full number: match either way.
    fn candidates(&self, kvno: Option<i64>, etype: i64) -> Vec<&KeyEntry> {
        self.entries
            .iter()
            .filter(|e| e.etype == etype)
            .filter(|e| kvno.is_none_or(|k| i64::from(e.kvno) == k || (e.kvno < 256 && i64::from(e.kvno) == k % 256)))
            .collect()
    }
}

/// What a successful AP exchange tells the HTTP layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    /// The client's name from the ticket (`alice` of `alice@AD.EXAMPLE.COM`).
    pub user: String,
    /// The client's realm.
    pub realm: String,
    /// The DER AP-REP the client asked for with mutual authentication, if it did.
    pub ap_rep: Option<Vec<u8>>,
}

#[derive(Default)]
struct Replay {
    /// authenticator hash -> unix time after which it can be forgotten.
    seen: HashMap<[u8; 32], i64>,
}

/// The accepting side: keys, accepted service names and the replay cache.
pub struct Acceptor {
    keytab: Keytab,
    realm: String,
    /// Lower case `HTTP/host` names.
    services: Vec<String>,
    replay: Mutex<Replay>,
}

fn component_text(s: &GeneralStringAsn1) -> String {
    String::from_utf8_lossy(s.as_bytes()).into_owned()
}

fn unix_of(t: &GeneralizedTimeAsn1) -> i64 {
    let d = &t.0;
    days_from_civil(i64::from(d.year()), i64::from(d.month()), i64::from(d.day())) * 86_400
        + i64::from(d.hour()) * 3600
        + i64::from(d.minute()) * 60
        + i64::from(d.second())
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A KerberosTime for a unix time (years 0..=9999 only).
pub fn kerberos_time(unix: i64) -> GeneralizedTimeAsn1 {
    let (days, secs) = (unix.div_euclid(86_400), unix.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    let date = Date::new(
        y.clamp(0, 9999) as u16,
        m as u8,
        d as u8,
        (secs / 3600) as u8,
        (secs % 3600 / 60) as u8,
        (secs % 60) as u8,
    )
    .expect("fields in range");
    GeneralizedTimeAsn1::from(date)
}

/// The text of a Kerberos principal name's components.
fn name_parts(n: &picky_krb::data_types::PrincipalName) -> Vec<String> {
    n.name_string.0.0.iter().map(component_text).collect()
}

fn int_of(i: &IntegerAsn1) -> Option<i64> {
    let b = i.as_signed_bytes_be();
    if b.is_empty() || b.len() > 8 {
        return None;
    }
    let mut v: i64 = if b[0] & 0x80 != 0 { -1 } else { 0 };
    for x in b {
        v = (v << 8) | i64::from(*x);
    }
    Some(v)
}

fn int(v: i64) -> IntegerAsn1 {
    let b = v.to_be_bytes();
    let skip = b.iter().take(7).take_while(|x| **x == 0).count();
    IntegerAsn1::from_bytes_be_signed(b[skip..].to_vec())
}

impl Acceptor {
    /// `services`: the accepted service principals without realm (`HTTP/exmail.example.com`).
    pub fn new(keytab: Keytab, realm: &str, services: &[String]) -> Acceptor {
        Acceptor {
            keytab,
            realm: realm.to_ascii_uppercase(),
            services: services.iter().map(|s| s.to_ascii_lowercase()).collect(),
            replay: Mutex::default(),
        }
    }

    /// Accepts a Kerberos AP-REQ (DER, without the GSS framing) at the current time.
    pub fn accept(&self, ap_req: &[u8]) -> Result<Accepted, KrbError> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs() as i64;
        self.accept_at(ap_req, now)
    }

    /// [`Acceptor::accept`] at a given unix time.
    pub fn accept_at(&self, ap_req: &[u8], now: i64) -> Result<Accepted, KrbError> {
        let req: ApReq = picky_asn1_der::from_bytes(ap_req).map_err(|_| KrbError::Malformed)?;
        let req = req.0;
        if int_of(&req.pvno.0) != Some(5) || int_of(&req.msg_type.0) != Some(14) {
            return Err(KrbError::Malformed);
        }
        let ap_options = req.ap_options.0.0.payload_view().first().copied().unwrap_or(0);
        // use-session-key (bit 1): the ticket is sealed with a session key (user-to-user): not served.
        if ap_options & 0x40 != 0 {
            return Err(KrbError::Malformed);
        }
        let mutual = ap_options & 0x20 != 0;
        let ticket = &req.ticket.0.0;
        if int_of(&ticket.tkt_vno.0) != Some(5) {
            return Err(KrbError::Malformed);
        }
        if !component_text(&ticket.realm.0).eq_ignore_ascii_case(&self.realm) {
            return Err(KrbError::Realm);
        }
        let sname = name_parts(&ticket.sname.0).join("/");
        if !self.services.iter().any(|s| s.eq_ignore_ascii_case(&sname)) {
            return Err(KrbError::Service(sname));
        }
        // The ticket: sealed with the service key (key usage 2).
        let enc = &ticket.enc_part.0;
        let etype = int_of(&enc.etype.0).ok_or(KrbError::Malformed)?;
        let kvno = enc.kvno.0.as_ref().and_then(|k| int_of(&k.0));
        let cipher_text: &[u8] = &enc.cipher.0.0;
        let suite = usize::try_from(etype).ok().and_then(|e| CipherSuite::try_from(e).ok());
        let Some(suite @ (CipherSuite::Aes128CtsHmacSha196 | CipherSuite::Aes256CtsHmacSha196)) = suite else {
            return Err(KrbError::Etype(etype));
        };
        let cipher = suite.cipher();
        let mut plain = None;
        let candidates = self.keytab.candidates(kvno, etype);
        for k in &candidates {
            if k.key.len() == cipher.key_size()
                && let Ok(p) = cipher.decrypt(&k.key, TICKET_REP, cipher_text)
            {
                plain = Some(p);
                break;
            }
        }
        let Some(plain) = plain else {
            return Err(if candidates.is_empty() { KrbError::NoKey(kvno.unwrap_or(-1), etype) } else { KrbError::Decrypt });
        };
        let part: EncTicketPart = picky_asn1_der::from_bytes(&plain).map_err(|_| KrbError::Malformed)?;
        let part = part.0;

        // Ticket flags: INVALID (bit 7) tickets are not usable.
        let flags = part.flags.0.0.payload_view();
        if flags.first().is_some_and(|b| b & 0x01 != 0) {
            return Err(KrbError::NotYetValid);
        }
        let start = part.starttime.0.as_ref().map(|t| unix_of(&t.0)).unwrap_or_else(|| unix_of(&part.auth_time.0));
        if start - now > MAX_SKEW {
            return Err(KrbError::NotYetValid);
        }
        if unix_of(&part.endtime.0) + MAX_SKEW < now {
            return Err(KrbError::Expired);
        }
        let session_etype = int_of(&part.key.0.key_type.0).ok_or(KrbError::Malformed)?;
        let session_suite = usize::try_from(session_etype).ok().and_then(|e| CipherSuite::try_from(e).ok());
        let Some(session_suite @ (CipherSuite::Aes128CtsHmacSha196 | CipherSuite::Aes256CtsHmacSha196)) = session_suite else {
            return Err(KrbError::Etype(session_etype));
        };
        let session_key: &[u8] = &part.key.0.key_value.0.0;
        let session_cipher = session_suite.cipher();
        if session_key.len() != session_cipher.key_size() {
            return Err(KrbError::Malformed);
        }

        // The authenticator: sealed with the session key (key usage 11).
        let aenc = &req.authenticator.0;
        let auth_plain = session_cipher.decrypt(session_key, AP_REQ_AUTHENTICATOR, &aenc.cipher.0.0).map_err(|_| KrbError::Decrypt)?;
        let auth: Authenticator = picky_asn1_der::from_bytes(&auth_plain).map_err(|_| KrbError::Malformed)?;
        let auth = auth.0;
        if int_of(&auth.authenticator_vno.0) != Some(5) {
            return Err(KrbError::Malformed);
        }
        let ticket_client = name_parts(&part.cname.0);
        let (crealm_t, crealm_a) = (component_text(&part.crealm.0), component_text(&auth.crealm.0));
        if ticket_client != name_parts(&auth.cname.0) || crealm_t != crealm_a {
            return Err(KrbError::NameMismatch);
        }
        // Only the client's own realm is served (no cross-realm trust is configured).
        if !crealm_t.eq_ignore_ascii_case(&self.realm) {
            return Err(KrbError::Realm);
        }
        // A user (NT-PRINCIPAL, one component); service principals and `host/...` names do not log on here.
        let [user] = ticket_client.as_slice() else { return Err(KrbError::Principal) };
        if user.is_empty() {
            return Err(KrbError::Principal);
        }
        let ctime = unix_of(&auth.ctime.0);
        if (ctime - now).abs() > MAX_SKEW {
            return Err(KrbError::Skew);
        }
        let cusec = int_of(&auth.cusec.0).ok_or(KrbError::Malformed)?;
        self.check_replay(&crealm_t, user, &sname, ctime, cusec, now)?;

        let ap_rep = mutual
            .then(|| {
                let enc = EncApRepPart::from(EncApRepPartInner {
                    ctime: ExplicitContextTag0::from(kerberos_time(ctime)),
                    cusec: ExplicitContextTag1::from(int(cusec)),
                    subkey: Optional::from(None),
                    seq_number: Optional::from(None),
                });
                let body = picky_asn1_der::to_vec(&enc).map_err(|_| KrbError::Malformed)?;
                let sealed = session_cipher.encrypt(session_key, AP_REP_ENC, &body).map_err(|_| KrbError::Decrypt)?;
                let rep = ApRep::from(ApRepInner {
                    pvno: ExplicitContextTag0::from(int(5)),
                    msg_type: ExplicitContextTag1::from(int(15)),
                    enc_part: ExplicitContextTag2::from(picky_krb::data_types::EncryptedData {
                        etype: ExplicitContextTag0::from(int(session_etype)),
                        kvno: Optional::from(None),
                        cipher: ExplicitContextTag2::from(OctetStringAsn1::from(sealed)),
                    }),
                });
                picky_asn1_der::to_vec(&rep).map_err(|_| KrbError::Malformed)
            })
            .transpose()?;
        Ok(Accepted { user: user.clone(), realm: crealm_t, ap_rep })
    }

    fn check_replay(&self, realm: &str, user: &str, service: &str, ctime: i64, cusec: i64, now: i64) -> Result<(), KrbError> {
        let mut h = Sha256::new();
        for part in [realm.as_bytes(), user.as_bytes(), service.as_bytes()] {
            h.update((part.len() as u32).to_be_bytes());
            h.update(part);
        }
        h.update(ctime.to_be_bytes());
        h.update(cusec.to_be_bytes());
        let key: [u8; 32] = h.finalize().into();
        let mut cache = self.replay.lock().unwrap_or_else(|e| e.into_inner());
        if cache.seen.len() >= MAX_REPLAY / 2 {
            cache.seen.retain(|_, until| *until >= now);
        }
        if cache.seen.get(&key).is_some_and(|until| *until >= now) {
            return Err(KrbError::Replay);
        }
        if cache.seen.len() >= MAX_REPLAY {
            // Full of live entries: refuse rather than forget one (fail closed).
            return Err(KrbError::Replay);
        }
        // Remembered while the authenticator could still pass the skew check.
        cache.seen.insert(key, ctime + MAX_SKEW + 1);
        Ok(())
    }
}

/// The accepted service principals (no realm): the configured list, else `HTTP/<hostname>` and
/// `HTTP/autodiscover.<domain>` for each accepted domain.
pub fn service_names(cfg: &Config, hostname: &str, domains: &[String]) -> Vec<String> {
    if !cfg.service_principals.is_empty() {
        return cfg.service_principals.iter().map(|s| s.split('@').next().unwrap_or(s).to_owned()).collect();
    }
    let mut v = vec![format!("HTTP/{hostname}")];
    v.extend(domains.iter().map(|d| format!("HTTP/autodiscover.{d}")));
    v
}

type CacheEntry = (Option<SystemTime>, String, Arc<Acceptor>);

fn cache() -> &'static Mutex<HashMap<PathBuf, CacheEntry>> {
    static C: std::sync::OnceLock<Mutex<HashMap<PathBuf, CacheEntry>>> = std::sync::OnceLock::new();
    C.get_or_init(Mutex::default)
}

fn load(path: &Path) -> Result<Keytab, String> {
    use std::io::Read;
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    f.take(MAX_KEYTAB + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_KEYTAB {
        return Err("keytab too large".into());
    }
    let k = Keytab::parse(&data).map_err(str::to_owned)?;
    if k.is_empty() {
        return Err("no AES keys in the keytab".into());
    }
    Ok(k)
}

/// The acceptor for the configuration: the keytab is read when first needed and again when its file changes
/// (the replay cache starts over then). `None` when it cannot be loaded (logged), so `Negotiate` stays NTLM only.
pub fn acceptor(cfg: &Config, hostname: &str, domains: &[String]) -> Option<Arc<Acceptor>> {
    let mtime = std::fs::metadata(&cfg.keytab).and_then(|m| m.modified()).ok();
    let signature = format!("{}|{}|{:?}", cfg.realm, hostname, (&cfg.service_principals, domains));
    let mut c = cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some((m, sig, a)) = c.get(&cfg.keytab)
        && *m == mtime
        && *sig == signature
    {
        return Some(a.clone());
    }
    match load(&cfg.keytab) {
        Ok(k) => {
            let a = Arc::new(Acceptor::new(k, &cfg.realm, &service_names(cfg, hostname, domains)));
            c.insert(cfg.keytab.clone(), (mtime, signature, a.clone()));
            Some(a)
        }
        Err(e) => {
            tracing::error!(keytab = %cfg.keytab.display(), error = %e, "Kerberos keytab unusable; Negotiate serves NTLM only");
            c.remove(&cfg.keytab);
            None
        }
    }
}

/// The mailbox of a Kerberos principal `user@REALM`.
///
/// Exchange finds the user by the SID in the ticket's PAC. The PAC is not read here, so the mailbox is that of the AD user with
/// this logon name (`sAMAccountName`, from the AD sync). A mailbox whose logon name is not known is found by its primary address:
/// `user@realm` when that is an accepted domain, else `user@<default domain>`. Never by an alias, and never a mailbox known to
/// belong to another AD user: a name that is one user's logon name may be in another's address. Unknown names, and kinds of
/// mailbox that cannot log on, are refused.
pub async fn account_for(
    store: &ex_store::Store,
    user: &str,
    realm: &str,
    domains: &[String],
    default_domain: Option<&str>,
) -> Result<ex_store::Account, AuthError> {
    let mut named = store.accounts_by_ad_logon_name(user).await?;
    if named.len() > 1 {
        tracing::warn!(user, mailboxes = named.len(), "Kerberos logon refused: several AD users have this logon name");
        return Err(AuthError::BadCredentials);
    }
    if let Some(a) = named.pop() {
        return crate::refuse_blocked(store, crate::may_login(store, a).await?).await;
    }
    let realm = realm.to_ascii_lowercase();
    let upn = domains.iter().any(|d| d.eq_ignore_ascii_case(&realm)).then(|| format!("{user}@{realm}"));
    for address in upn.into_iter().chain(crate::normalize_login(user, default_domain)) {
        let Some(a) = store.account_by_address(&address).await?.filter(|a| a.primary_address.eq_ignore_ascii_case(&address)) else {
            continue;
        };
        if let Some(owner) = store.ad_logon_name(a.id).await?
            && !user.contains('@')
            && owner.to_lowercase() != user.to_lowercase()
        {
            tracing::info!(user, mailbox = %a.primary_address, "Kerberos logon refused: the address belongs to another AD user");
            return Err(AuthError::BadCredentials);
        }
        // A refused account is not passed over for another one of the same user name.
        return crate::refuse_blocked(store, crate::may_login(store, a).await?).await;
    }
    Err(AuthError::BadCredentials)
}

/// Building blocks for tests and tools that play the KDC and the client.
#[doc(hidden)]
pub mod testing {
    use super::*;
    use picky_krb::data_types::{
        AuthenticatorInner, EncTicketPartInner, EncryptedData, EncryptionKey, KerberosFlags, PrincipalName, TicketInner,
        TransitedEncoding,
    };
    use picky_krb::messages::ApReqInner;

    /// A keytab (version 2) with these entries: (principal as `HTTP/host`, realm, kvno, etype, key).
    pub fn keytab(entries: &[(&str, &str, u32, u16, &[u8])]) -> Vec<u8> {
        let mut out = vec![5, 2];
        for (princ, realm, kvno, etype, key) in entries {
            let comps: Vec<&str> = princ.split('/').collect();
            let mut rec = (comps.len() as u16).to_be_bytes().to_vec();
            rec.extend((realm.len() as u16).to_be_bytes());
            rec.extend(realm.as_bytes());
            for c in comps {
                rec.extend((c.len() as u16).to_be_bytes());
                rec.extend(c.as_bytes());
            }
            rec.extend(1u32.to_be_bytes());
            rec.extend(0u32.to_be_bytes());
            rec.push((*kvno & 0xff) as u8);
            rec.extend(etype.to_be_bytes());
            rec.extend((key.len() as u16).to_be_bytes());
            rec.extend(*key);
            rec.extend(kvno.to_be_bytes());
            out.extend((rec.len() as u32).to_be_bytes());
            out.extend(rec);
        }
        out
    }

    fn string(s: &str) -> GeneralStringAsn1 {
        GeneralStringAsn1::from(Ia5String::from_string(s.to_owned()).expect("ASCII"))
    }

    fn principal(name_type: i64, parts: &[&str]) -> PrincipalName {
        PrincipalName {
            name_type: ExplicitContextTag0::from(int(name_type)),
            name_string: ExplicitContextTag1::from(Asn1SequenceOf::from(parts.iter().map(|p| string(p)).collect::<Vec<_>>())),
        }
    }

    /// What a KDC puts into a service ticket and a client into its authenticator.
    pub struct Spec<'a> {
        pub realm: &'a str,
        /// Service principal, `HTTP/exmail.example.com`.
        pub service: &'a str,
        pub client: &'a str,
        pub client_realm: &'a str,
        pub service_key: &'a [u8],
        pub service_etype: i64,
        pub kvno: i64,
        pub session_key: &'a [u8],
        pub session_etype: i64,
        pub start: i64,
        pub end: i64,
        /// Authenticator time.
        pub ctime: i64,
        pub cusec: i64,
        pub mutual: bool,
        /// Ticket flags first byte (0 = none; 0x01 = INVALID).
        pub flags: u8,
    }

    fn seal(etype: i64, key: &[u8], usage: i32, data: &[u8]) -> Vec<u8> {
        // An etype this module cannot seal with (RC4 ...) gets filler: the acceptor must refuse it by etype.
        match CipherSuite::try_from(usize::try_from(etype).expect("etype")) {
            Ok(suite) => suite.cipher().encrypt(key, usage, data).expect("encrypt"),
            Err(_) => vec![0xAB; 48],
        }
    }

    /// An AP-REQ (DER) as a client would send it.
    pub fn ap_req(s: &Spec<'_>) -> Vec<u8> {
        let part = EncTicketPart::from(EncTicketPartInner {
            flags: ExplicitContextTag0::from(KerberosFlags::from(BitString::with_bytes(vec![s.flags, 0, 0, 0]))),
            key: ExplicitContextTag1::from(EncryptionKey {
                key_type: ExplicitContextTag0::from(int(s.session_etype)),
                key_value: ExplicitContextTag1::from(OctetStringAsn1::from(s.session_key.to_vec())),
            }),
            crealm: ExplicitContextTag2::from(string(s.client_realm)),
            cname: ExplicitContextTag3::from(principal(1, &[s.client])),
            transited: picky_asn1::wrapper::ExplicitContextTag4::from(TransitedEncoding {
                tr_type: ExplicitContextTag0::from(int(0)),
                contents: ExplicitContextTag1::from(OctetStringAsn1::from(Vec::new())),
            }),
            auth_time: picky_asn1::wrapper::ExplicitContextTag5::from(kerberos_time(s.start)),
            starttime: Optional::from(Some(picky_asn1::wrapper::ExplicitContextTag6::from(kerberos_time(s.start)))),
            endtime: picky_asn1::wrapper::ExplicitContextTag7::from(kerberos_time(s.end)),
            renew_till: Optional::from(None),
            caddr: Optional::from(None),
            authorization_data: Optional::from(None),
        });
        let sealed = seal(s.service_etype, s.service_key, TICKET_REP, &picky_asn1_der::to_vec(&part).expect("ticket"));
        let ticket = ApplicationTag::<TicketInner, 1>::from(TicketInner {
            tkt_vno: ExplicitContextTag0::from(int(5)),
            realm: ExplicitContextTag1::from(string(s.realm)),
            sname: ExplicitContextTag2::from(principal(2, &s.service.split('/').collect::<Vec<_>>())),
            enc_part: ExplicitContextTag3::from(EncryptedData {
                etype: ExplicitContextTag0::from(int(s.service_etype)),
                kvno: Optional::from(Some(ExplicitContextTag1::from(int(s.kvno)))),
                cipher: ExplicitContextTag2::from(OctetStringAsn1::from(sealed)),
            }),
        });
        let auth = Authenticator::from(AuthenticatorInner {
            authenticator_vno: ExplicitContextTag0::from(int(5)),
            crealm: ExplicitContextTag1::from(string(s.client_realm)),
            cname: ExplicitContextTag2::from(principal(1, &[s.client])),
            cksum: Optional::from(None),
            cusec: picky_asn1::wrapper::ExplicitContextTag4::from(int(s.cusec)),
            ctime: picky_asn1::wrapper::ExplicitContextTag5::from(kerberos_time(s.ctime)),
            subkey: Optional::from(None),
            seq_number: Optional::from(None),
            authorization_data: Optional::from(None),
        });
        let sealed_auth = seal(s.session_etype, s.session_key, AP_REQ_AUTHENTICATOR, &picky_asn1_der::to_vec(&auth).expect("authenticator"));
        let opts = if s.mutual { 0x20 } else { 0 };
        let req = ApReq::from(ApReqInner {
            pvno: ExplicitContextTag0::from(int(5)),
            msg_type: ExplicitContextTag1::from(int(14)),
            ap_options: ExplicitContextTag2::from(BitStringAsn1::from(BitString::with_bytes(vec![opts, 0, 0, 0]))),
            ticket: ExplicitContextTag3::from(ApplicationTag::from(ticket.0)),
            authenticator: picky_asn1::wrapper::ExplicitContextTag4::from(EncryptedData {
                etype: ExplicitContextTag0::from(int(s.session_etype)),
                kvno: Optional::from(None),
                cipher: ExplicitContextTag2::from(OctetStringAsn1::from(sealed_auth)),
            }),
        });
        picky_asn1_der::to_vec(&req).expect("ap-req")
    }

    /// Decrypts an AP-REP (DER) with the session key and returns the echoed (ctime, cusec).
    pub fn read_ap_rep(rep: &[u8], session_key: &[u8], session_etype: i64) -> Option<(i64, i64)> {
        let rep: ApRep = picky_asn1_der::from_bytes(rep).ok()?;
        let plain = CipherSuite::try_from(usize::try_from(session_etype).ok()?).ok()?.cipher().decrypt(session_key, AP_REP_ENC, &rep.0.enc_part.0.cipher.0.0).ok()?;
        let enc: EncApRepPart = picky_asn1_der::from_bytes(&plain).ok()?;
        Some((unix_of(&enc.0.ctime.0), int_of(&enc.0.cusec.0)?))
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    const K256: [u8; 32] = [7; 32];
    const K128: [u8; 16] = [9; 16];
    const SESSION: [u8; 32] = [3; 32];
    const NOW: i64 = 1_800_000_000;

    fn acceptor() -> Acceptor {
        let kt = keytab(&[
            ("HTTP/exmail.example.com", "AD.EXAMPLE.COM", 3, 18, &K256),
            ("HTTP/exmail.example.com", "AD.EXAMPLE.COM", 3, 17, &K128),
            ("HTTP/exmail.example.com", "AD.EXAMPLE.COM", 3, 23, &[1; 16]),
        ]);
        Acceptor::new(Keytab::parse(&kt).unwrap(), "ad.example.com", &["HTTP/exmail.example.com".into()])
    }

    fn spec() -> Spec<'static> {
        Spec {
            realm: "AD.EXAMPLE.COM",
            service: "HTTP/exmail.example.com",
            client: "alice",
            client_realm: "AD.EXAMPLE.COM",
            service_key: &K256,
            service_etype: 18,
            kvno: 3,
            session_key: &SESSION,
            session_etype: 18,
            start: NOW - 60,
            end: NOW + 36_000,
            ctime: NOW,
            cusec: 123,
            mutual: true,
            flags: 0,
        }
    }

    #[test]
    fn time_conversion_round_trips() {
        for t in [0, 951_782_400, NOW, 4_102_444_799] {
            assert_eq!(unix_of(&kerberos_time(t)), t);
        }
    }

    #[test]
    fn accepts_and_answers_the_mutual_auth_request() {
        let a = acceptor();
        let r = a.accept_at(&ap_req(&spec()), NOW).unwrap();
        assert_eq!((r.user.as_str(), r.realm.as_str()), ("alice", "AD.EXAMPLE.COM"));
        let rep = r.ap_rep.expect("AP-REP");
        assert_eq!(read_ap_rep(&rep, &SESSION, 18), Some((NOW, 123)));
        // AES128 service key and session key too; no AP-REP without the mutual option.
        let mut s = spec();
        (s.service_key, s.service_etype, s.mutual) = (&K128, 17, false);
        let r = acceptor().accept_at(&ap_req(&s), NOW).unwrap();
        assert!(r.ap_rep.is_none());
    }

    #[test]
    fn refuses_what_a_kdc_would_not_have_issued() {
        let a = acceptor();
        let try_with = |f: &dyn Fn(&mut Spec<'static>), at: i64| {
            let mut s = spec();
            f(&mut s);
            a.accept_at(&ap_req(&s), at)
        };
        assert_eq!(try_with(&|s| s.service_key = &[8; 32], NOW), Err(KrbError::Decrypt));
        assert_eq!(try_with(&|s| s.kvno = 4, NOW), Err(KrbError::NoKey(4, 18)));
        assert_eq!(try_with(&|s| s.service_etype = 23, NOW), Err(KrbError::Etype(23)));
        assert!(matches!(try_with(&|s| s.service = "HTTP/other.example.com", NOW), Err(KrbError::Service(_))));
        assert_eq!(try_with(&|s| s.realm = "OTHER.COM", NOW), Err(KrbError::Realm));
        assert_eq!(try_with(&|s| s.client_realm = "OTHER.COM", NOW), Err(KrbError::Realm));
        assert_eq!(try_with(&|s| s.end = NOW - 400, NOW), Err(KrbError::Expired));
        assert_eq!(try_with(&|s| s.start = NOW + 4000, NOW), Err(KrbError::NotYetValid));
        assert_eq!(try_with(&|s| s.flags = 1, NOW), Err(KrbError::NotYetValid));
        assert_eq!(try_with(&|s| s.ctime = NOW - 301, NOW), Err(KrbError::Skew));
        assert_eq!(try_with(&|s| s.ctime = NOW + 301, NOW), Err(KrbError::Skew));
        assert_eq!(try_with(&|s| s.client = "host", NOW).map(|r| r.user), Ok("host".into()));
    }

    #[test]
    fn replay_is_refused_until_the_skew_window_passes() {
        let a = acceptor();
        let req = ap_req(&spec());
        a.accept_at(&req, NOW).unwrap();
        assert_eq!(a.accept_at(&req, NOW + 1), Err(KrbError::Replay));
        // A new authenticator (other microseconds) is fine.
        let mut s = spec();
        s.cusec = 124;
        a.accept_at(&ap_req(&s), NOW).unwrap();
    }

    #[test]
    fn hostile_input_never_panics() {
        let a = acceptor();
        let good = ap_req(&spec());
        for n in 0..good.len() {
            assert!(a.accept_at(&good[..n], NOW).is_err());
        }
        for i in (0..good.len()).step_by(7) {
            let mut bad = good.clone();
            bad[i] ^= 0xFF;
            let _ = a.accept_at(&bad, NOW);
        }
        for junk in [&[][..], &[0x6E, 0x84, 0xFF, 0xFF, 0xFF, 0xFF][..], &[0x6E, 0x03, 0x30, 0x01, 0x00][..]] {
            assert!(a.accept_at(junk, NOW).is_err());
        }
    }

    #[test]
    fn keytab_parsing() {
        let kt = keytab(&[("HTTP/h", "R", 300, 18, &K256), ("HTTP/h", "R", 1, 23, &[1; 16])]);
        let k = Keytab::parse(&kt).unwrap();
        assert_eq!(k.entries.len(), 1, "RC4 is skipped");
        assert_eq!(k.entries[0].kvno, 300);
        assert_eq!(k.candidates(Some(300), 18).len(), 1);
        assert_eq!(k.candidates(Some(301), 18).len(), 0);
        for n in 0..kt.len() {
            let _ = Keytab::parse(&kt[..n]);
        }
        assert!(Keytab::parse(b"\x05\x01").is_err());
        assert!(Keytab::parse(&[5, 2, 0x7F, 0xFF, 0xFF, 0xFF]).is_err());
        assert!(format!("{:?}", k.entries[0]).contains("redacted"));
    }

    #[test]
    fn gss_framing_round_trips() {
        let t = wrap_gss(OID_MS_KRB5, TOK_AP_REQ, b"abc");
        assert_eq!(unwrap_gss(&t), Some((OID_MS_KRB5, TOK_AP_REQ, &b"abc"[..])));
        assert_eq!(unwrap_gss(&t[..t.len() - 1]), None);
        assert_eq!(unwrap_gss(&[]), None);
    }

    #[test]
    fn default_service_names() {
        let c = Config { keytab: "k".into(), realm: "R".into(), service_principals: vec![] };
        assert_eq!(
            service_names(&c, "exmail.example.com", &["example.com".into()]),
            vec!["HTTP/exmail.example.com", "HTTP/autodiscover.example.com"]
        );
    }
}
