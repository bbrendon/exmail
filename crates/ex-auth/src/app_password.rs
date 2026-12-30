//! App passwords: per-device secrets for clients that cannot sign in through the identity provider (not an
//! Exchange feature; off unless a mailbox has app passwords or the federated marker).
//!
//! * A secret is 30 characters of a 31-symbol alphabet (no `i`, `l`, `o`, `0`, `1`), about 148 bits, shown once
//!   as six groups of five joined by `-`. Clients may type it with or without the dashes, in any case.
//! * Only an Argon2 hash is stored, plus the NT hash of the two spellings NTLM can see (with and without the
//!   dashes, lower case), so Outlook's NTLM sign-in works against the same secret.
//! * Verification never says which part failed: unknown mailbox, wrong secret, revoked secret and a secret that
//!   is not valid for the protocol all end in `BadCredentials`. So does any app password of a mailbox whose AD user
//!   is disabled (AD sync), as Exchange refuses a disabled AD account.

use crate::{AuthError, cache::Secret, nt_hash, verify_password};
use ex_store::{Account, AppPasswordRow, AppProtocol, Store};
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

pub const ALPHABET: &[u8; 31] = b"abcdefghjkmnpqrstuvwxyz23456789";
pub const SECRET_LEN: usize = 30;
const GROUP: usize = 5;

/// How a client reached us: which protocol (for app password scoping) and from where (recorded as last use).
#[derive(Debug, Clone, Copy, Default)]
pub struct Via {
    pub protocol: Option<AppProtocol>,
    pub ip: Option<IpAddr>,
}

impl Via {
    pub fn new(protocol: AppProtocol, ip: Option<IpAddr>) -> Self {
        Self {
            protocol: Some(protocol),
            ip,
        }
    }
}

/// A fresh secret in the displayed form `xxxxx-xxxxx-xxxxx-xxxxx-xxxxx-xxxxx`.
pub fn generate_secret() -> String {
    let mut out = String::with_capacity(SECRET_LEN + SECRET_LEN / GROUP);
    let mut n = 0;
    // Rejection sampling: 248 = 31 * 8 is the largest multiple of 31 that fits a byte, so every symbol is equally likely.
    while n < SECRET_LEN {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("OS random source");
        for x in b {
            if x < 248 && n < SECRET_LEN {
                if n > 0 && n % GROUP == 0 {
                    out.push('-');
                }
                out.push(ALPHABET[(x % 31) as usize] as char);
                n += 1;
            }
        }
    }
    out
}

/// The canonical form of something a client sent as a password, if it can be an app password at all (right
/// length and alphabet after dropping dashes and spaces and lower-casing). Anything else is not even tried.
pub fn normalize(input: &str) -> Option<String> {
    if input.len() > 64 {
        return None;
    }
    let s: String = input
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    (s.len() == SECRET_LEN && s.bytes().all(|b| ALPHABET.contains(&b))).then_some(s)
}

#[cfg(test)]
fn display(plain: &str) -> String {
    plain
        .as_bytes()
        .chunks(GROUP)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join("-")
}

/// A newly created app password.
pub struct Created {
    pub id: i64,
    /// The secret, in displayed form. Shown to the administrator once; not recoverable afterwards.
    pub secret: String,
}

/// Creates an app password for a mailbox.
pub async fn create(
    store: &Store,
    account_id: i64,
    label: &str,
    protocols: &[AppProtocol],
) -> Result<Created, AuthError> {
    let secret = generate_secret();
    let plain = normalize(&secret).expect("generated secrets are well formed");
    let hash = crate::hash_password(&plain);
    let mut nt = nt_hash(&secret).to_vec();
    nt.extend_from_slice(&nt_hash(&plain));
    let id = store
        .add_app_password(account_id, label, &hash, &nt, protocols)
        .await?;
    Ok(Created { id, secret })
}

/// `{"main_password":["smtp",...]}`: the account setting `federated`. Present = the mailbox signs in through
/// the identity provider and its own password is refused, except on the listed protocols.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Federated {
    #[serde(default)]
    pub main_password: Vec<String>,
}

impl Federated {
    pub fn allows_main(&self, p: Option<AppProtocol>) -> bool {
        p.is_some_and(|p| {
            self.main_password
                .iter()
                .any(|s| AppProtocol::parse(s) == Some(p))
        })
    }
}

const FEDERATED_KEY: &str = "federated";

/// The federated marker of a mailbox. An unreadable value counts as federated with nothing allowed (fail closed).
pub async fn federated(store: &Store, account_id: i64) -> Result<Option<Federated>, AuthError> {
    Ok(store.get_config(account_id, FEDERATED_KEY).await?.map(|v| {
        serde_json::from_value(v).unwrap_or_else(|e| {
            tracing::error!(account_id, error = %e, "unreadable \"federated\" account setting; treating the mailbox as federated");
            Federated::default()
        })
    }))
}

pub async fn set_federated(
    store: &Store,
    account_id: i64,
    f: Option<&Federated>,
) -> Result<(), AuthError> {
    let v = f.map(|f| serde_json::to_value(f).expect("plain struct serialises"));
    Ok(store
        .set_config(account_id, FEDERATED_KEY, v.as_ref())
        .await?)
}

/// Checks a presented password against the mailbox's app passwords. `Ok(Some(id))` when one matches and is valid
/// for the protocol (the sign-in is recorded); `Ok(None)` otherwise.
pub(crate) async fn verify(
    store: &Store,
    account: &Account,
    password: &str,
    via: Via,
) -> Result<Option<i64>, AuthError> {
    let Some(plain) = normalize(password) else {
        return Ok(None);
    };
    let rows = store.active_app_passwords(account.id).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let key = |secret| crate::cache::Key {
        account: account.id,
        source: ex_core::config::AuthSource::Local,
        secret,
    };
    let (own, none) = (|r: &AppPasswordRow| key(Secret::App(r.id)), key(Secret::NoApp));
    let binding = rows
        .iter()
        .map(|r| r.id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut found: Option<&AppPasswordRow> = rows
        .iter()
        .find(|r| crate::cache::hit(own(r), &r.hash, &plain));
    if found.is_none() {
        if crate::cache::rejected_recently(none, &binding, &plain) {
            return Ok(None);
        }
        // Every row is checked whether or not an earlier one matched, so the time does not tell which one it was.
        let hashes: Vec<String> = rows.iter().map(|r| r.hash.clone()).collect();
        let p = plain.clone();
        let hits = crate::argon::run(move || {
            hashes
                .iter()
                .map(|h| verify_password(&p, h))
                .collect::<Vec<_>>()
        })
        .await?;
        found = hits.iter().position(|ok| *ok).and_then(|i| rows.get(i));
        match found {
            Some(r) => crate::cache::insert(own(r), &r.hash, &plain, crate::cache::TTL),
            None => crate::cache::insert_rejected(none, &binding, &plain),
        }
    }
    let Some(row) = found else { return Ok(None) };
    // Scoping is checked after the secret, and answered like a wrong secret.
    if !via.protocol.is_some_and(|p| row.allows(p)) {
        tracing::info!(user = %account.primary_address, app_password = row.id, "app password refused: not valid for this protocol");
        return Ok(None);
    }
    // A disabled or deleted AD user cannot sign in (AccountValidationContextBase.CheckAccount). Checked
    // after the secret, cache hit or not, so the answer and the time are those of a wrong secret.
    if store.account_sign_in_refused(account.id).await? {
        tracing::info!(user = %account.primary_address, app_password = row.id, "app password refused: the AD account is disabled or gone");
        return Ok(None);
    }
    note_used(store, row, via.ip).await;
    Ok(Some(row.id))
}

/// Records a sign-in, at most once a minute per address so that chatty clients do not turn every request into a write.
pub(crate) async fn note_used(store: &Store, row: &AppPasswordRow, ip: Option<IpAddr>) {
    let ip = ip.map(|i| i.to_string());
    let fresh = row.last_used.is_some_and(|t| ex_store_now() - t < 60) && row.last_ip == ip;
    if !fresh && let Err(e) = store.touch_app_password(row.id, ip.as_deref()).await {
        tracing::warn!(app_password = row.id, error = %e, "could not record app password use");
    }
}

fn ex_store_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// An NTLM secret to try: the NT hash and, for an app password, which one it belongs to.
#[derive(Debug, Clone)]
pub struct NtlmCandidate {
    pub nt_hash: [u8; 16],
    pub app_password: Option<AppPasswordRow>,
}

/// Records the sign-in of an NTLM candidate that verified.
pub async fn note_ntlm_success(store: &Store, c: &NtlmCandidate, ip: Option<IpAddr>) {
    if let Some(row) = &c.app_password {
        note_used(store, row, ip).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_well_formed_and_distinct() {
        let a = generate_secret();
        assert_eq!(a.len(), 35);
        assert_eq!(a.matches('-').count(), 5);
        assert_ne!(a, generate_secret());
        let plain = normalize(&a).unwrap();
        assert_eq!(display(&plain), a);
        assert_eq!(normalize(&a.to_uppercase()).unwrap(), plain);
        assert_eq!(normalize(&plain).unwrap(), plain);
        assert!(normalize("hunter2").is_none());
        assert!(normalize(&format!("{plain}0")).is_none());
        assert!(
            normalize(&"0".repeat(30)).is_none(),
            "0 is not in the alphabet"
        );
    }
}
