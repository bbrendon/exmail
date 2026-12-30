//! Forms-based logon cookies and the anti-CSRF canary.
//!
//! Exchange (`FbaModule.SetCadataCookies` / `ParseCadataCookies`) keeps the user's credentials in the cookies `cadata`
//! (AES encrypted), `cadataKey` + `cadataIV` (the AES key and IV, RSA encrypted to the server certificate), `cadataSig`
//! (HMAC over the encrypted data) and `cadataTTL` (expiry and the logon flags, encrypted). Nothing but the server ever
//! reads them, so exmail keeps the names (except `cadataKey`/`cadataIV`) and the lifetime rules but puts signed tokens
//! in them: no password is stored in a cookie, and `pwtag` ends the session when the account's password changes.
//!
//! The canary (`Canary15Cookie`, cookie `X-OWA-CANARY`) is bound to the user the same way.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

type HmacSha256 = Hmac<Sha256>;

/// `FbaModule.TtlReissueDivisor`.
const TTL_REISSUE_DIVISOR: u64 = 2;
/// `FbaModule.MowaKeyTimeToLiveInMinutes`.
pub const MOWA_TIMEOUT_MINUTES: u32 = 960;
/// `flags` bit of the logon form: "this is a private computer".
pub const FLAG_PRIVATE: u32 = 4;
/// `flags` bit of a session that came from the AD FS claims sign-in (`crate::adfs`); not part of the logon form.
pub const FLAG_ADFS: u32 = 0x100;
/// `flags` bit of a session that came from the OpenID Connect sign-in (`crate::oidc`, not part of Exchange).
pub const FLAG_OIDC: u32 = 0x200;

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The server's signing key: 32 random bytes kept in `<data_dir>/owa-session.key` (so sessions survive a restart).
pub fn key(data_dir: &Path) -> Vec<u8> {
    static KEYS: OnceLock<Mutex<HashMap<PathBuf, Vec<u8>>>> = OnceLock::new();
    let mut m = KEYS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(data_dir.to_path_buf())
        .or_insert_with(|| {
            let path = data_dir.join("owa-session.key");
            if let Ok(b) = std::fs::read(&path)
                && b.len() == 32
            {
                return b;
            }
            let mut k = vec![0u8; 32];
            // Never sign sessions with a predictable key: no randomness, no OWA logon.
            getrandom::fill(&mut k).expect("no random numbers for the OWA session key");
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
            if let Err(e) = opts.open(&path).and_then(|mut f| f.write_all(&k)) {
                tracing::warn!(error = %e, "cannot save the OWA session key; sessions end at restart");
            }
            k
        })
        .clone()
}

pub(crate) fn mac(key: &[u8], domain: &str, data: &str) -> String {
    let mut h = HmacSha256::new_from_slice(key).expect("hmac accepts any key length");
    h.update(domain.as_bytes());
    h.update(&[0]);
    h.update(data.as_bytes());
    B64.encode(h.finalize().into_bytes())
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) fn seal(key: &[u8], domain: &str, payload: &str) -> String {
    format!("{}.{}", B64.encode(payload), mac(key, domain, payload))
}

pub(crate) fn open(key: &[u8], domain: &str, token: &str) -> Option<String> {
    let (p, sig) = token.split_once('.')?;
    let payload = String::from_utf8(B64.decode(p).ok()?).ok()?;
    same(&mac(key, domain, &payload), sig).then_some(payload)
}

/// First 8 bytes of SHA-256 of the account's password version (empty for a mailbox without a password): changes with the password.
pub fn password_tag(version: Option<&str>) -> String {
    let d = Sha256::digest(version.unwrap_or("").as_bytes());
    d[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The [`password_tag`] of an account now. Exchange has the password itself in `cadata` and signs in with it on every request, so
/// a session ends when the password changes; this ends it for local passwords at once, for AD ones at the next AD sync.
pub async fn current_tag(store: &ex_store::Store, account: &ex_store::Account) -> Result<String, ex_store::Error> {
    Ok(password_tag(store.password_version(account).await?.as_deref()))
}

/// Lifetime of a session in seconds: `(divisor + 1) * (minutes * 60 / divisor)` as in `FbaModule`
/// (private 480 min -> 720 min). A public timeout longer than the private one raises the private one; the private one
/// raises MOWA's.
pub fn lifetime_secs(flags: u32, private_min: u32, public_min: u32, mowa: bool) -> u64 {
    let t = |m: u32| (TTL_REISSUE_DIVISOR + 1) * (u64::from(m) * 60 / TTL_REISSUE_DIVISOR);
    let public = t(public_min);
    let private = t(private_min).max(public);
    let mowa_t = t(MOWA_TIMEOUT_MINUTES).max(private);
    if mowa {
        mowa_t
    } else if flags & FLAG_PRIVATE != 0 {
        private
    } else {
        public
    }
}

/// A logon decoded from valid cookies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub account_id: i64,
    pub issued: u64,
    pub expires: u64,
    pub flags: u32,
    pub pwtag: String,
}

/// The cookies (name, value) of a fresh logon.
pub fn issue(key: &[u8], account_id: i64, pwtag: &str, flags: u32, lifetime: u64) -> Vec<(&'static str, String)> {
    let now = now();
    let cadata = seal(key, "cadata", &format!("{account_id}|{now}|{flags}|{pwtag}"));
    let ttl = seal(key, "cadataTTL", &format!("{}|{flags}|{account_id}", now + lifetime));
    let sig = mac(key, "cadataSig", &cadata);
    vec![("cadata", cadata), ("cadataTTL", ttl), ("cadataSig", sig)]
}

#[derive(Debug, PartialEq, Eq)]
pub enum Expired {
    /// Cookies are not ours or were altered: treated as not logged on (reason 0).
    Invalid,
    /// `cadataTTL` has passed: the logon page says the session timed out (reason 3).
    Timeout,
}

/// Validates the three cookies.
pub fn parse(key: &[u8], cadata: &str, ttl: &str, sig: &str) -> Result<Session, Expired> {
    if !same(&mac(key, "cadataSig", cadata), sig) {
        return Err(Expired::Invalid);
    }
    let p = open(key, "cadata", cadata).ok_or(Expired::Invalid)?;
    let mut it = p.split('|');
    let account_id: i64 = it.next().and_then(|v| v.parse().ok()).ok_or(Expired::Invalid)?;
    let issued = it.next().and_then(|v| v.parse().ok()).ok_or(Expired::Invalid)?;
    let flags = it.next().and_then(|v| v.parse().ok()).ok_or(Expired::Invalid)?;
    let pwtag = it.next().ok_or(Expired::Invalid)?.to_owned();
    let t = open(key, "cadataTTL", ttl).ok_or(Expired::Invalid)?;
    let mut it = t.split('|');
    let expires: u64 = it.next().and_then(|v| v.parse().ok()).ok_or(Expired::Invalid)?;
    let _flags = it.next();
    if it.next().and_then(|v| v.parse::<i64>().ok()) != Some(account_id) {
        return Err(Expired::Invalid);
    }
    if expires <= now() {
        return Err(Expired::Timeout);
    }
    Ok(Session { account_id, issued, expires, flags, pwtag })
}

impl Session {
    /// Exchange re-issues the cookies once half of the timeout has passed since they were issued.
    pub fn needs_reissue(&self, lifetime: u64) -> bool {
        now().saturating_sub(self.issued) >= lifetime / (TTL_REISSUE_DIVISOR + 1)
    }
}

/// A new canary value for a user (`Canary15`): bound to the account; sent as cookie `X-OWA-CANARY` and returned by the
/// client in the `X-OWA-CANARY` header of every POST.
pub fn canary(key: &[u8], account_id: i64) -> String {
    let mut b = [0u8; 12];
    let _ = getrandom::fill(&mut b);
    seal(key, "canary", &format!("{account_id}|{}", B64.encode(b)))
}

/// True when `value` is a canary issued to this account.
pub fn canary_valid(key: &[u8], account_id: i64, value: &str) -> bool {
    open(key, "canary", value).is_some_and(|p| p.split('|').next().and_then(|v| v.parse::<i64>().ok()) == Some(account_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_round_trip_and_reject_forgery() {
        let key = vec![7u8; 32];
        let c = issue(&key, 5, &password_tag(Some("h")), FLAG_PRIVATE, 720 * 60);
        let get = |n: &str| c.iter().find(|(k, _)| *k == n).unwrap().1.clone();
        let s = parse(&key, &get("cadata"), &get("cadataTTL"), &get("cadataSig")).unwrap();
        assert_eq!((s.account_id, s.flags), (5, 4));
        assert_eq!(s.pwtag, password_tag(Some("h")));
        assert_ne!(password_tag(Some("h")), password_tag(Some("h2")));
        assert_eq!(parse(&[8u8; 32], &get("cadata"), &get("cadataTTL"), &get("cadataSig")), Err(Expired::Invalid));
        assert_eq!(parse(&key, &get("cadata"), &get("cadataTTL"), "x"), Err(Expired::Invalid));
        // The TTL cookie of another account does not go with this cadata.
        let other = issue(&key, 6, "", 0, 60);
        assert_eq!(parse(&key, &get("cadata"), &other[1].1, &get("cadataSig")), Err(Expired::Invalid));
        // An expired TTL is a timeout, not a forgery.
        let old = seal(&key, "cadataTTL", &format!("{}|4|5", now() - 5));
        assert_eq!(parse(&key, &get("cadata"), &old, &get("cadataSig")), Err(Expired::Timeout));
    }

    #[test]
    fn lifetimes_follow_fba_module() {
        // Private 480 min -> 3 * (480*60/2) s = 720 min; public 15 min -> 22.5 min; MOWA 960 min -> 1440 min.
        assert_eq!(lifetime_secs(4, 480, 15, false), 720 * 60);
        assert_eq!(lifetime_secs(0, 480, 15, false), 1350);
        assert_eq!(lifetime_secs(4, 480, 15, true), 1440 * 60);
        // A public timeout longer than the private one raises the private one.
        assert_eq!(lifetime_secs(4, 10, 20, false), 3 * (20 * 60 / 2));
    }

    #[test]
    fn canary_is_bound_to_the_account() {
        let key = vec![1u8; 32];
        let c = canary(&key, 3);
        assert!(canary_valid(&key, 3, &c));
        assert!(!canary_valid(&key, 4, &c));
        assert!(!canary_valid(&key, 3, "garbage"));
    }
}
