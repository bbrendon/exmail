//! DKIM signatures (RFC 6376) on mail that leaves through the outbound queue, with the keys of `New-DkimSigningConfig`. Exchange
//! Server has no DKIM signer, and without a configuration nothing here changes a message. See `docs/dkim.md`.
//!
//! A signature says "this domain vouches for the message", so only mail that originates here gets one: the queue entry
//! carries the decision `delivery` took (see [`crate::delivery::originates`]). The signature is made at transmission, over the
//! bytes the next server reads; the message in the queue stays as it is.

use crate::mime;
use base64::{Engine, engine::general_purpose::STANDARD};
use ex_core::config::Dns;
use ex_directory::shell::{BoxFut, DkimKeys};
use ex_http::AppState;
use ex_store::{
    Store,
    dkim::{Canonicalization, DkimSet, PrivateKey, SigningConfig},
};
use mail_auth::{
    crypto::{Algorithm, HashOutput, RsaKey, Sha256, SigningKey},
    dkim::DkimSigner,
    headers::{HeaderWriter, Writable},
};
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
};
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

/// The header fields a signature covers: every instance that the message has. Trace fields (`Received`, `Return-Path`), `Bcc`,
/// `Resent-*` and the `X-` fields change or grow on the way and are left out.
///
/// The first two lists are signed once more than the message has them (RFC 6376 section 8.15). Without that, somebody who got
/// a signed message could send it on with a second Subject on top: the signature would verify, and many clients show the
/// first one. These are covered even when the message has none, since each changes by itself what the reader sees or answers: a
/// Content-Type added to a message without one turns its plain text into HTML, and a Content-Disposition turns it into an attachment.
const SEALED: &[&str] = &["From", "Subject", "To", "Cc", "Reply-To", "MIME-Version", "Content-Type", "Content-Transfer-Encoding", "Content-Disposition"];
/// These are sealed only when the message has them: a server on the way may add a missing Date or Message-ID.
const SEALED_IF_PRESENT: &[&str] = &["Sender", "Date", "Message-ID", "In-Reply-To", "References"];
/// Signed when present, as RFC 8058 wants for the unsubscribe fields, but not sealed: a mailing list adds its own.
const SIGNED_IF_PRESENT: &[&str] = &["List-Id", "List-Unsubscribe", "List-Unsubscribe-Post"];

/// The names for `h=`. The signer takes every instance of a listed field, and keeps a name for which no instance is left over:
/// that one says "no further field of this name".
fn signed_names(message: &[u8]) -> Vec<&'static str> {
    let present: Vec<String> = mime::headers(message).into_iter().map(|(n, _)| n).collect();
    let has = |n: &&&str| present.iter().any(|p| p.eq_ignore_ascii_case(n));
    let sealed = SEALED_IF_PRESENT.iter().filter(has);
    let twice = SEALED.iter().filter(has).chain(sealed.clone());
    SEALED.iter().chain(sealed).chain(SIGNED_IF_PRESENT.iter().filter(has)).chain(twice).copied().collect()
}

fn read_key(key: &PrivateKey) -> Result<RsaKey<Sha256>, String> {
    RsaKey::from_key_der(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.pkcs8()))).map_err(|e| format!("not an RSA key of at least 2048 bits: {e}"))
}

/// The key, when it belongs to the TXT record `record`. What receivers find there would refute the signatures of another one.
fn read_key_of(key: &PrivateKey, record: &str) -> Result<RsaKey<Sha256>, String> {
    let key = read_key(key)?;
    if spki_record(&key) != record { Err("the private key does not belong to the public key of the configuration".into()) } else { Ok(key) }
}

fn spki_record(key: &RsaKey<Sha256>) -> String {
    format!("v=DKIM1; k=rsa; p={}", STANDARD.encode(rsa_spki(&key.public_key())))
}

/// The value of the TXT record of a key.
pub(crate) fn record_of(key: &PrivateKey) -> Result<String, String> {
    Ok(spki_record(&read_key(key)?))
}

/// The tags of a key record, without the white space around names and values.
fn tags(record: &str) -> Result<Vec<(&str, &str)>, String> {
    let mut tags: Vec<(&str, &str)> = vec![];
    for part in record.split(';').map(str::trim_ascii).filter(|p| !p.is_empty()) {
        let (name, value) = part.split_once('=').ok_or("the record is not a list of tags (name=value; name=value)")?;
        let name = name.trim_ascii();
        // RFC 6376 section 3.2: then the whole list is invalid. Some verifiers compare without case.
        if tags.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
            return Err(format!("the record has the tag {} twice", shown(&name.to_ascii_lowercase())));
        }
        // By the same section `P` is another tag than `p`, which one verifier ignores and the next takes for it.
        if ["V", "H", "K", "N", "P", "S", "T"].contains(&name) {
            return Err(format!("the record has the tag {name} in capitals"));
        }
        tags.push((name, value.trim_ascii()));
    }
    Ok(tags)
}

/// Text from DNS on a terminal: anybody who controls the answer chose it.
fn shown(text: &str) -> String {
    text.chars().take(20).flat_map(char::escape_default).collect()
}

/// Does the published record name the key of `ours` (a value [`record_of`] wrote), in a way that a receiver accepts for mail?
/// `Err` says what is wrong with it.
fn matches_record(record: &str, ours: &str) -> Result<(), String> {
    let tags = tags(record)?;
    let tag = |name: &str| tags.iter().find(|(n, _)| *n == name).map(|(_, v)| *v);
    let allows = |name: &str, one_of: &[&str]| tag(name).is_none_or(|v| v.split(':').any(|i| one_of.contains(&i.trim_ascii())));
    if tag("v").is_some_and(|v| v != "DKIM1") {
        return Err("the record is not a DKIM key record (v=DKIM1)".into());
    }
    if tags.iter().skip(1).any(|(n, _)| *n == "v") {
        return Err("v= is not the first tag of the record".into());
    }
    // Values are case-sensitive where the RFC does not say otherwise, and it does not for k=, h= and s=.
    let kind = tag("k").unwrap_or("rsa");
    if kind != "rsa" {
        return Err(format!("the record is for a key of type {}, the key here is rsa", shown(kind)));
    }
    if !allows("h", &["sha256"]) {
        return Err("the record does not allow SHA-256 signatures (h=)".into());
    }
    if !allows("s", &["email", "*"]) {
        return Err("the record is not for mail (s=)".into());
    }
    let public = ours.split_once("p=").and_then(|(_, p)| STANDARD.decode(p).ok()).unwrap_or_default();
    let published: String = match tag("p") {
        None => return Err("the record has no public key (p=)".into()),
        Some(p) => p.chars().filter(|c| !c.is_ascii_whitespace()).collect(),
    };
    if published.is_empty() {
        return Err("the published key is revoked (empty p=)".into());
    }
    match STANDARD.decode(published) {
        // The key may also be published as the RSAPublicKey without the structure around it.
        Ok(der) if der == public || rsa_spki(&der) == public => Ok(()),
        Ok(_) => Err("the published key is a different key".into()),
        Err(_) => Err("the published key is not valid base64".into()),
    }
}

fn generate() -> Result<(PrivateKey, String), String> {
    use aws_lc_rs::{encoding::AsDer, rsa};
    let failed = |_| "the RSA key could not be generated".to_owned();
    let key = rsa::KeyPair::generate(rsa::KeySize::Rsa2048).map_err(failed)?;
    let key = PrivateKey::from_pkcs8(AsDer::<aws_lc_rs::encoding::Pkcs8V1Der>::as_der(&key).map_err(failed)?.as_ref().to_vec());
    let record = record_of(&key)?;
    Ok((key, record))
}

/// The keys and the DNS of the DKIM cmdlets (`Env::dkim`).
pub struct ShellDkim {
    dns: Dns,
}

impl ShellDkim {
    pub fn new(dns: Dns) -> Self {
        Self { dns }
    }
}

impl DkimKeys for ShellDkim {
    fn generate(&self) -> BoxFut<'_, Result<(PrivateKey, String), String>> {
        // Looking for the primes takes from a tenth of a second to more than one.
        Box::pin(async { tokio::task::spawn_blocking(generate).await.map_err(|e| e.to_string())? })
    }

    fn usable(&self, key: &PrivateKey, value: &str) -> bool {
        read_key_of(key, value).is_ok()
    }

    fn published<'a>(&'a self, name: &'a str, value: &'a str) -> BoxFut<'a, Result<(), String>> {
        Box::pin(async move {
            let records = crate::dns::Lookups::fresh(&self.dns)?.txt(name).await.map_err(|e| match e {
                crate::dns::DnsError::NxDomain => "there is no such name in DNS",
                crate::dns::DnsError::Temp => "the DNS lookup failed",
            })?;
            match records.as_slice() {
                [] => Err("there is no TXT record".into()),
                [one] => matches_record(one, value),
                // Which of them a receiver takes is undefined (RFC 6376 section 3.6.2.2).
                _ => Err(format!("there are {} TXT records, only one is allowed", records.len())),
            }
        })
    }
}

/// SubjectPublicKeyInfo around an RSAPublicKey: the form every DKIM verifier reads.
fn rsa_spki(pkcs1: &[u8]) -> Vec<u8> {
    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let len = content.len().to_be_bytes();
        let len = &len[len.iter().position(|b| *b != 0).unwrap_or(len.len() - 1)..];
        let mut out = vec![tag];
        if content.len() >= 0x80 {
            out.push(0x80 | len.len() as u8);
        }
        out.extend_from_slice(len);
        out.extend_from_slice(content);
        out
    }
    // AlgorithmIdentifier: rsaEncryption (1.2.840.113549.1.1.1), NULL.
    const RSA: &[u8] = &[0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
    tlv(0x30, &[RSA, &tlv(0x03, &[&[0], pkcs1].concat())].concat())
}

/// A cached key behind the signer, which wants to own its key.
struct Shared(Arc<RsaKey<Sha256>>);

impl SigningKey for Shared {
    type Hasher = Sha256;
    fn sign(&self, input: impl Writable) -> mail_auth::Result<Vec<u8>> {
        self.0.sign(input)
    }
    fn hash(&self, data: impl Writable) -> HashOutput {
        self.0.hash(data)
    }
    fn algorithm(&self) -> Algorithm {
        self.0.algorithm()
    }
}

/// A key that signs, as it was read from the store.
struct Parsed {
    /// The TXT record it belongs to, and the stored form it was parsed from.
    record: String,
    private: PrivateKey,
    key: Arc<RsaKey<Sha256>>,
    /// The log says that the stored one is damaged and this one goes on.
    told: bool,
}

/// The keys parsed so far, by the GUID of the configuration.
static KEYS: OnceLock<Mutex<HashMap<String, Parsed>>> = OnceLock::new();

fn parsed() -> MutexGuard<'static, HashMap<String, Parsed>> {
    KEYS.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The key that signs for `c`, parsed once. A new key takes the place of the one before.
///
/// When the stored key was damaged after this process had read it, the one in memory goes on signing: its record is still the
/// one in DNS, and mail would leave unsigned otherwise. A key that an administrator removed, or replaced (then the record is
/// another one), is not damaged and is never used again.
fn active_key(set: &DkimSet, c: &SigningConfig) -> Result<Arc<RsaKey<Sha256>>, String> {
    let (public, private) = (c.key(c.active), set.private_key(c, c.active));
    let Some(public) = public.filter(|_| private.is_some() || set.is_damaged(c, c.active)) else {
        parsed().remove(&c.guid);
        return Err("the key is missing in the store".into());
    };
    if let Some(p) = parsed().get_mut(&c.guid).filter(|p| p.record == public.record && private == Some(&p.private)) {
        p.told = false;
        return Ok(p.key.clone());
    }
    let read = private.map_or(Err("the stored key is damaged".into()), |k| read_key_of(k, &public.record).map(|key| (k, Arc::new(key))));
    let mut keys = parsed();
    match read {
        Ok((private, key)) => {
            keys.insert(c.guid.clone(), Parsed { record: public.record.clone(), private: private.clone(), key: key.clone(), told: false });
            Ok(key)
        }
        Err(e) => {
            let Some(p) = keys.get_mut(&c.guid).filter(|p| p.record == public.record) else {
                keys.remove(&c.guid);
                return Err(e);
            };
            if !std::mem::replace(&mut p.told, true) {
                tracing::error!(domain = %c.domain, selector = c.active.name(), error = %e, "the stored DKIM key cannot be used any more; this server goes on signing with the one it has in memory, until it stops. Rotate-DkimSigningConfig -Force makes another key");
            }
            Ok(p.key.clone())
        }
    }
}

/// Reads the keys that sign before a message needs them, so that damage to the store finds them in memory, and forgets those
/// that sign no more.
async fn keep_keys(store: &Store) {
    let Ok(set) = store.dkim().await else { return };
    for c in &set.configs {
        if c.enabled {
            // Logged with the message that goes out unsigned for it.
            let _ = active_key(&set, c);
        } else {
            parsed().remove(&c.guid);
        }
    }
}

/// The address of the From header, when the message has exactly one From with exactly one address. Anything two parsers could
/// read differently is `None`: the signature would vouch for an address the recipient does not see.
pub(crate) fn from_address(raw: &[u8]) -> Option<String> {
    let (end, _) = mime::header_block(raw);
    let head = &raw[..end];
    // A CR on its own is a line break to some readers.
    if head.contains(&0) || head.iter().enumerate().any(|(i, b)| *b == b'\r' && head.get(i + 1).is_some_and(|n| *n != b'\n')) {
        return None;
    }
    let exact = head.split(|b| *b == b'\n').filter(|l| l.get(..5).is_some_and(|n| n.eq_ignore_ascii_case(b"from:"))).count();
    let values = mime::header_values(raw, "from");
    let [value] = values.as_slice() else { return None };
    let list = mime::addresses_in(value);
    let [address] = list.as_slice() else { return None };
    if exact != 1 {
        return None;
    }
    let head = [head, b"\r\n"].concat();
    let parsed = mail_parser::MessageParser::new().parse_headers(&head)?;
    let from = parsed.from()?;
    let mut boxes = from.mailboxes();
    let (first, second) = (boxes.next()?, boxes.next());
    let same = first.address().is_some_and(|a| a.eq_ignore_ascii_case(address));
    (same && second.is_none() && from.iter().count() == 1).then(|| address.clone())
}

/// The message as the receiver has it after removing the dot-stuffing: every line ends with CRLF, the last one too (what
/// `queue::dot_stuff` makes of it, without the stuffing).
pub(crate) fn canonical(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    let mut prev = 0u8;
    for &b in data {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// What goes on the wire for a queued message: signed when it `originates` here and signing is enabled for the domain of its
/// From, else the message as it is. A signature that cannot be made is logged and the message goes without it.
pub(crate) async fn outgoing<'a>(store: &Store, originates: bool, data: &'a [u8]) -> Cow<'a, [u8]> {
    if !originates {
        return Cow::Borrowed(data);
    }
    let set = match store.dkim().await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "the DKIM signing configurations cannot be read; the message goes out unsigned");
            return Cow::Borrowed(data);
        }
    };
    if !set.configs.iter().any(|c| c.enabled) {
        return Cow::Borrowed(data);
    }
    let Some(from) = from_address(data) else { return Cow::Borrowed(data) };
    let Some(config) = set.signing(crate::delivery::domain_of(&from)).cloned() else { return Cow::Borrowed(data) };
    // Hashing a large message and an RSA signature are work for a thread of their own.
    let (domain, selector, raw) = (config.domain.clone(), config.active.name(), data.to_vec());
    let signed = tokio::task::spawn_blocking(move || sign(&set, &config, &raw)).await.unwrap_or_else(|e| Err(e.to_string()));
    signed.map(Cow::Owned).unwrap_or_else(|e| {
        tracing::error!(%domain, selector, error = %e, "DKIM signing failed; the message goes out unsigned");
        Cow::Borrowed(data)
    })
}

/// `data` in its canonical form with the signature of `c` in front.
fn sign(set: &DkimSet, c: &SigningConfig, data: &[u8]) -> Result<Vec<u8>, String> {
    let rule = |v: Canonicalization| match v {
        Canonicalization::Relaxed => mail_auth::dkim::Canonicalization::Relaxed,
        Canonicalization::Simple => mail_auth::dkim::Canonicalization::Simple,
    };
    let message = canonical(data);
    let signature = DkimSigner::from_key(Shared(active_key(set, c)?))
        .domain(c.domain.as_str())
        .selector(c.active.name())
        .headers(signed_names(&message))
        .header_canonicalization(rule(c.header_canonicalization))
        .body_canonicalization(rule(c.body_canonicalization))
        .sign(&message)
        .map_err(|e| e.to_string())?;
    Ok([signature.to_header().as_bytes(), &message].concat())
}

/// How often the store is asked for changes of other processes.
const REFRESH: Duration = Duration::from_secs(3);
/// How often the server looks for a rotation that is due.
const TICK: Duration = Duration::from_secs(60);
/// How long it waits after one could not be completed.
const RETRY: Duration = Duration::from_secs(600);

/// The tasks of the running server: it picks up what the cmdlets changed in another process, and lets the new key of a
/// rotation take over.
pub async fn run(state: AppState) {
    let refresh = async {
        let mut told = None;
        loop {
            match refresh(&state.store, &mut told).await {
                Some(Ok(text)) => tracing::info!("{text}"),
                Some(Err(text)) => tracing::error!("{text}"),
                None => {}
            }
            tokio::time::sleep(REFRESH).await;
        }
    };
    let rotate = async {
        let keys = ShellDkim::new(state.config.dns.clone());
        loop {
            let done = rotate_due(&state.store, &keys, chrono::Utc::now().timestamp()).await;
            tokio::time::sleep(if done { TICK } else { RETRY }).await;
        }
    };
    tokio::join!(refresh, rotate);
}

/// One look at the stored configurations, and what there is to log about it: a fault once, when it appears or becomes another
/// one, and its end. `told` is the fault of the last look.
pub(crate) async fn refresh(store: &Store, told: &mut Option<String>) -> Option<Result<String, String>> {
    let fault = store.refresh_dkim().await.err().map(|e| e.to_string());
    keep_keys(store).await;
    let Some(fault) = fault else {
        return told.take().map(|_| Ok("the DKIM signing configurations can be read again".into()));
    };
    if told.as_ref() == Some(&fault) {
        return None;
    }
    *told = Some(fault.clone());
    Some(Err(format!("the DKIM signing configurations cannot be read; this server goes on with those it knows, and after a restart it signs no mail: {fault}")))
}

/// Completes every rotation whose date has come and whose new key is in DNS. Signing with a key that nobody can look up would
/// be worse than going on with the old one, so a rotation without its record waits and is logged. `false`: one waits.
pub(crate) async fn rotate_due(store: &Store, keys: &dyn DkimKeys, now: i64) -> bool {
    let set = match store.load_dkim().await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "the DKIM signing configurations cannot be read, so no key rotation can be completed");
            return false;
        }
    };
    let mut done = true;
    for c in &set.configs {
        let Some(r) = c.pending().filter(|r| r.on <= now) else { continue };
        let Some(next) = c.key(r.to) else { continue };
        if set.private_key(c, r.to).is_none_or(|k| !keys.usable(k, &next.record)) {
            tracing::error!(domain = %c.domain, selector = r.to.name(), "the DKIM key rotation is due, but the private key of the new selector is missing in the store or damaged; the old key goes on signing. Rotate-DkimSigningConfig -Force makes another key");
            done = false;
            continue;
        }
        let name = c.record_name(r.to);
        if let Err(e) = keys.published(&name, &next.record).await {
            tracing::error!(domain = %c.domain, record = %name, error = %e, "the DKIM key rotation is due, but the DNS record of the new key is not right; the old key goes on signing");
            done = false;
            continue;
        }
        // `false`: another process was faster, or an administrator changed something meanwhile.
        let completed = store.update_dkim(|s| {
            s.check(Some(&c.guid), |k, v| keys.usable(k, v));
            Ok(s.complete_rotation(&c.guid, &next.record, now))
        });
        match completed.await {
            // Turned off after a theft: nothing else would say that the time has come to turn it on.
            Ok(true) if !c.enabled => tracing::warn!(domain = %c.domain, selector = r.to.name(), "the new DKIM key has taken over, but signing is turned off for the domain; Set-DkimSigningConfig -Enabled $true turns it on"),
            Ok(true) => tracing::info!(domain = %c.domain, selector = r.to.name(), "the new DKIM key signs from now on"),
            Ok(false) => {}
            Err(e) => {
                tracing::error!(domain = %c.domain, error = %e, "the DKIM key rotation could not be completed");
                done = false;
            }
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_from_dns_cannot_control_the_terminal() {
        let e = matches_record(&format!("v=DKIM1; k=\x1b[2J\x07\u{202e}{}; p=AA==", "x".repeat(5000)), "v=DKIM1; k=rsa; p=AQ==").unwrap_err();
        assert!(e.contains("\\u{1b}[2J") && e.is_ascii() && !e.contains(|c: char| c.is_control()) && e.len() < 300, "{e:?}");
    }

    #[test]
    fn the_from_address_must_be_unambiguous() {
        let of = |h: &str| from_address(format!("{h}Subject: s\r\n\r\nFrom: body@x.test\r\n").as_bytes());
        assert_eq!(of("From: Ann <Ann@Example.test>\r\n").as_deref(), Some("Ann@Example.test"));
        assert_eq!(of("fROM:\r\n \"a, b@y.test\" <ann@example.test>\r\n").as_deref(), Some("ann@example.test"));
        assert_eq!(of(""), None);
        assert_eq!(of("From: a@x.test\r\nFrom: b@x.test\r\n"), None);
        assert_eq!(of("From: a@x.test\r\nFrom : b@x.test\r\n"), None);
        assert_eq!(of("From : a@x.test\r\n"), None);
        assert_eq!(of("From: a@x.test, b@x.test\r\n"), None);
        assert_eq!(of("From: team: a@x.test, b@x.test;\r\n"), None);
        assert_eq!(of("From: nobody\r\n"), None);
        assert_eq!(of("From: a@x.test\rFrom: b@x.test\r\n"), None);
        // No blank line after the header, bare LF.
        assert_eq!(from_address(b"Subject: s\nFrom: a@x.test").as_deref(), Some("a@x.test"));
    }

    #[test]
    fn the_canonical_form_is_what_a_receiver_unstuffs() {
        for m in [&b""[..], b"A: b\n\nx\n.y\n..z\r\n\n", b"A: b\r\n\r\nno end", b".", b"A: b\r\n\r\n\r\n.\r\n", b"a\rb\r", b"\n", b"\r\n.", b"A: b\n\n\xff\xfe.\n"] {
            let wire = crate::queue::dot_stuff(m);
            let body = wire.strip_suffix(b".\r\n").unwrap();
            let mut seen = vec![];
            for line in body.split_inclusive(|b| *b == b'\n') {
                assert_ne!(line, b".\r\n", "the terminator inside {m:?}");
                seen.extend_from_slice(line.strip_prefix(b".").unwrap_or(line));
            }
            assert_eq!(seen, canonical(m), "{m:?}");
            // Stuffing the canonical form gives the same bytes, so SIZE and signature speak of the same message.
            assert_eq!(crate::queue::dot_stuff(&canonical(m)), wire);
        }
    }
}
