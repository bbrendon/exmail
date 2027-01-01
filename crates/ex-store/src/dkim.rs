//! The DKIM signing configurations (`New-/Set-/Rotate-/Get-DkimSigningConfig`) and their private keys, as the cmdlets store
//! them and the outbound queue signs with them.
//!
//! Two records of `dir_meta`: [`KEY`] has the settings with the public keys, [`PRIVATE_KEYS`] the private keys alone, so
//! that nothing that reads or shows the settings comes near a private key. Both are written in one transaction and read in
//! one statement. The [`Store`](crate::Store) caches them, so that a message costs no database read.

use crate::{Error, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// The `dir_meta` key of the settings.
pub const KEY: &str = "dkim_signing_configs";
/// The `dir_meta` key of the private keys.
const PRIVATE_KEYS: &str = "dkim_private_keys";

/// The two names a key can have in DNS. One of them signs, the other is free for the next key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Selector {
    Selector1,
    Selector2,
}

impl Selector {
    pub fn name(self) -> &'static str {
        match self {
            Selector::Selector1 => "selector1",
            Selector::Selector2 => "selector2",
        }
    }

    pub fn other(self) -> Selector {
        match self {
            Selector::Selector1 => Selector::Selector2,
            Selector::Selector2 => Selector::Selector1,
        }
    }
}

/// RFC 6376 section 3.4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Canonicalization {
    #[default]
    Relaxed,
    Simple,
}

impl Canonicalization {
    pub fn name(self) -> &'static str {
        match self {
            Canonicalization::Relaxed => "Relaxed",
            Canonicalization::Simple => "Simple",
        }
    }
}

/// The public half of a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicKey {
    /// The value of the TXT record.
    pub record: String,
    pub bits: u16,
    pub created: i64,
}

/// A private key (PKCS#8 DER). It has no `Display`, and `Debug` says nothing about it.
#[derive(Clone, PartialEq, Eq)]
pub struct PrivateKey(Vec<u8>);

impl PrivateKey {
    pub fn from_pkcs8(der: Vec<u8>) -> PrivateKey {
        PrivateKey(der)
    }

    pub fn pkcs8(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivateKey(..)")
    }
}

/// An entry of the record of the private keys.
#[derive(Clone)]
enum Stored {
    Key(PrivateKey),
    /// It counts as missing, but it stays as it is until another key takes its place: somebody may be able to repair it. It can
    /// still have most of the key in it.
    Damaged(serde_json::Value),
}

impl Stored {
    fn value(&self) -> serde_json::Value {
        match self {
            Stored::Key(k) => STANDARD.encode(&k.0).into(),
            Stored::Damaged(v) => v.clone(),
        }
    }
}

impl std::fmt::Debug for Stored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Stored::Key(_) => "Key(..)",
            Stored::Damaged(_) => "Damaged(..)",
        })
    }
}

/// A key change under way, or the last one: `to` takes over from `from` at `on` at the earliest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rotation {
    pub from: Selector,
    pub to: Selector,
    pub on: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningConfig {
    /// The domain of the From addresses, in lower case; also the name of the object.
    pub domain: String,
    pub admin_display_name: String,
    pub enabled: bool,
    pub header_canonicalization: Canonicalization,
    pub body_canonicalization: Canonicalization,
    /// The selector that signs.
    pub active: Selector,
    pub selector1: Option<PublicKey>,
    pub selector2: Option<PublicKey>,
    pub rotation: Option<Rotation>,
    pub guid: String,
    pub created: i64,
    pub changed: i64,
}

impl SigningConfig {
    /// A disabled configuration with its first key, for selector1.
    pub fn new(domain: &str, key: PublicKey) -> SigningConfig {
        SigningConfig {
            domain: domain.to_ascii_lowercase(),
            admin_display_name: String::new(),
            enabled: false,
            header_canonicalization: Canonicalization::Relaxed,
            body_canonicalization: Canonicalization::Relaxed,
            active: Selector::Selector1,
            created: key.created,
            changed: key.created,
            selector1: Some(key),
            selector2: None,
            rotation: None,
            guid: uuid::Uuid::new_v4().to_string(),
        }
    }

    pub fn key(&self, s: Selector) -> Option<&PublicKey> {
        match s {
            Selector::Selector1 => self.selector1.as_ref(),
            Selector::Selector2 => self.selector2.as_ref(),
        }
    }

    /// The name of the TXT record of a selector.
    pub fn record_name(&self, s: Selector) -> String {
        format!("{}._domainkey.{}", s.name(), self.domain)
    }

    /// The rotation whose new key does not sign yet.
    pub fn pending(&self) -> Option<&Rotation> {
        self.rotation.as_ref().filter(|r| r.to != self.active)
    }
}

/// All configurations with their private keys, as read at one moment.
#[derive(Debug, Clone, Default)]
pub struct DkimSet {
    pub configs: Vec<SigningConfig>,
    keys: BTreeMap<String, Stored>,
    /// The record of the private keys as a whole cannot be read, so all of them count as missing.
    unreadable: bool,
    /// The stored settings this set was read from (the poll compares them). Every new key changes them too.
    revision: String,
}

fn key_id(c: &SigningConfig, s: Selector) -> String {
    format!("{}/{}", c.guid, s.name())
}

impl DkimSet {
    /// The set in the two rows. Damaged settings are an error, since nobody can tell what was in them. A damaged private key
    /// is a missing one, which a new key repairs: as an error it would stop every cmdlet and the signing for all domains.
    fn read(rows: Vec<(String, Vec<u8>)>) -> Result<DkimSet> {
        let mut rows: BTreeMap<String, Vec<u8>> = rows.into_iter().collect();
        let broken = |e: String| Error::Invalid(format!("DKIM signing configurations: {e}"));
        let revision = rows.remove(KEY).map(String::from_utf8).transpose().map_err(|e| broken(e.to_string()))?;
        let configs: Vec<SigningConfig> = revision.as_deref().map(serde_json::from_str).transpose().map_err(|e| broken(e.to_string()))?.unwrap_or_default();
        // What the parser says can quote the value, so it is not passed on.
        let (stored, unreadable) = match rows.remove(PRIVATE_KEYS).map(|v| serde_json::from_slice::<BTreeMap<String, serde_json::Value>>(&v)) {
            None => (BTreeMap::new(), false),
            Some(Ok(stored)) => (stored, false),
            Some(Err(_)) => (BTreeMap::new(), true),
        };
        let read = |v: serde_json::Value| match v.as_str().and_then(|v| STANDARD.decode(v).ok()).filter(|k| !k.is_empty()) {
            Some(key) => Stored::Key(PrivateKey(key)),
            None => Stored::Damaged(v),
        };
        let keys = stored.into_iter().map(|(id, v)| (id, read(v))).collect();
        Ok(DkimSet { configs, keys, unreadable, revision: revision.unwrap_or_default() })
    }

    /// The selectors with their configurations.
    fn selectors(&self) -> impl Iterator<Item = (&SigningConfig, Selector)> {
        self.configs.iter().flat_map(|c| [Selector::Selector1, Selector::Selector2].map(|s| (c, s)))
    }

    /// What of the private keys is stored but damaged, in words. These keys count as missing.
    pub fn damaged(&self) -> Vec<String> {
        if self.unreadable {
            return vec!["all of them".into()];
        }
        // Only names that are known: the damage can be anywhere.
        let name = |id: &String| self.selectors().find(|(c, s)| key_id(c, *s) == *id).map_or("one of no known domain".into(), |(c, s)| format!("{} of {}", s.name(), c.domain));
        self.keys.iter().filter(|(_, k)| matches!(k, Stored::Damaged(_))).map(|(id, _)| name(id)).collect()
    }

    /// Whether the whole record of the private keys is damaged. Nothing but [`DkimSet::replace_active`] may write it anew.
    pub fn unreadable(&self) -> bool {
        self.unreadable
    }

    /// Whether there is something in place of this private key that is none. `false` for a key that was removed.
    pub fn is_damaged(&self, c: &SigningConfig, s: Selector) -> bool {
        self.unreadable || matches!(self.keys.get(&key_id(c, s)), Some(Stored::Damaged(_)))
    }

    /// Counts the private keys as damaged that `usable` refuses; it gets each with the value of its TXT record. What is
    /// readable text can still be no key, or the key of another record, and this crate cannot tell. `only`: the GUID of the
    /// one configuration to look at.
    pub fn check(&mut self, only: Option<&str>, usable: impl Fn(&PrivateKey, &str) -> bool) {
        for c in self.configs.iter().filter(|c| only.is_none_or(|g| g == c.guid)) {
            for s in [Selector::Selector1, Selector::Selector2] {
                if let Some(k) = self.keys.get_mut(&key_id(c, s))
                    && let Stored::Key(private) = k
                    && !c.key(s).is_some_and(|p| usable(private, &p.record))
                {
                    *k = Stored::Damaged(k.value());
                }
            }
        }
    }

    fn values(&self) -> BTreeMap<String, serde_json::Value> {
        self.keys.iter().map(|(id, k)| (id.clone(), k.value())).collect()
    }

    /// The configuration that signs for `domain` (exactly this domain).
    pub fn signing(&self, domain: &str) -> Option<&SigningConfig> {
        self.configs.iter().find(|c| c.enabled && c.domain.eq_ignore_ascii_case(domain))
    }

    pub fn private_key(&self, c: &SigningConfig, s: Selector) -> Option<&PrivateKey> {
        match self.keys.get(&key_id(c, s)) {
            Some(Stored::Key(k)) => Some(k),
            _ => None,
        }
    }

    /// Adds a configuration made by [`SigningConfig::new`].
    pub fn add(&mut self, c: SigningConfig, private: PrivateKey) -> Result<()> {
        if self.configs.iter().any(|o| o.domain.eq_ignore_ascii_case(&c.domain)) {
            return Err(Error::Conflict(c.domain));
        }
        self.keys.insert(key_id(&c, c.active), Stored::Key(private));
        self.configs.push(c);
        Ok(())
    }

    /// Gives the selector that does not sign a new key, which takes over at `on` at the earliest. `false` while another
    /// rotation is under way, or when the configuration is gone.
    pub fn begin_rotation(&mut self, guid: &str, key: PublicKey, private: PrivateKey, on: i64) -> bool {
        let Some(c) = self.configs.iter_mut().find(|c| c.guid == guid && c.pending().is_none()) else { return false };
        let (from, to) = (c.active, c.active.other());
        c.changed = key.created;
        match to {
            Selector::Selector1 => c.selector1 = Some(key),
            Selector::Selector2 => c.selector2 = Some(key),
        }
        c.rotation = Some(Rotation { from, to, on });
        self.keys.insert(key_id(c, to), Stored::Key(private));
        true
    }

    /// Another key for the selector that waits, whatever happened to the one before; the time starts again. `false` when
    /// none waits. The record of the key before completes nothing any more, see [`DkimSet::complete_rotation`].
    pub fn replace_pending(&mut self, guid: &str, key: PublicKey, private: PrivateKey, on: i64) -> bool {
        let Some(c) = self.configs.iter_mut().find(|c| c.guid == guid && c.pending().is_some()) else { return false };
        c.rotation = None;
        self.begin_rotation(guid, key, private, on)
    }

    /// Another key for the selector that should sign, when the private key of the old one is gone. Signing is off until an
    /// administrator has published it; a key that waits is dropped. `false` while the old one is there.
    ///
    /// This is the way out when private keys are damaged, so it also starts a new record when the whole one is, and drops
    /// damaged entries that belong to no configuration, which nothing else would ever replace.
    pub fn replace_active(&mut self, guid: &str, key: PublicKey, private: PrivateKey) -> bool {
        let Some(c) = self.configs.iter_mut().find(|c| c.guid == guid) else { return false };
        let (active, other) = (key_id(c, c.active), key_id(c, c.active.other()));
        if matches!(self.keys.get(&active), Some(Stored::Key(_))) {
            return false;
        }
        let waits = c.pending().is_some();
        c.enabled = false;
        c.rotation = None;
        c.changed = key.created;
        let (mine, next) = match c.active {
            Selector::Selector1 => (&mut c.selector1, &mut c.selector2),
            Selector::Selector2 => (&mut c.selector2, &mut c.selector1),
        };
        *mine = Some(key);
        if waits {
            *next = None;
        }
        self.keys.remove(&other);
        self.keys.insert(active, Stored::Key(private));
        self.unreadable = false;
        let known: Vec<String> = self.selectors().map(|(c, s)| key_id(c, s)).collect();
        self.keys.retain(|id, k| matches!(k, Stored::Key(_)) || known.contains(id));
        true
    }

    /// The new key of a due rotation signs from now on. `record` is the key the caller found in DNS: `false` when the
    /// rotation that waits now is another one, is not due or was completed meanwhile. The private key that is done signing
    /// is forgotten; its public key stays, since mail under way needs the record a while longer.
    pub fn complete_rotation(&mut self, guid: &str, record: &str, now: i64) -> bool {
        let Some(c) = self.configs.iter_mut().find(|c| c.guid == guid) else { return false };
        let Some(r) = c.pending().filter(|r| r.on <= now).cloned() else { return false };
        if c.key(r.to).is_none_or(|k| k.record != record) || !matches!(self.keys.get(&key_id(c, r.to)), Some(Stored::Key(_))) {
            return false;
        }
        c.active = r.to;
        c.changed = now;
        self.keys.remove(&key_id(c, r.from));
        true
    }
}

/// The two rows. As bytes, so that text that is none does not count as a store that cannot be read.
const ROWS: &str = "SELECT key, CAST(value AS BLOB) FROM dir_meta WHERE key IN (?, ?)";

/// The cell the store keeps the current set in.
#[derive(Debug, Default)]
pub(crate) struct Cell {
    current: std::sync::RwLock<Option<Arc<DkimSet>>>,
    /// Held from reading or writing the records until `current` is set, so that what was read earlier never replaces what was
    /// read or written later: a stolen key would sign again after it was turned off. A message takes the current set without it.
    turn: tokio::sync::Mutex<()>,
}

pub(crate) type Cache = Arc<Cell>;

/// The answer to a change that would throw away what is left of a record nobody can read.
const UNREADABLE: &str = "The stored DKIM private keys are damaged as a whole, and this change would overwrite what is left of them. Restore them from a backup, or run Rotate-DkimSigningConfig -Force for each domain to make new keys.";

impl crate::Store {
    /// The configurations as this process knows them, read from the store the first time only.
    pub async fn dkim(&self) -> Result<Arc<DkimSet>> {
        match self.known_dkim() {
            Some(s) => Ok(s),
            None => self.load_dkim().await,
        }
    }

    fn known_dkim(&self) -> Option<Arc<DkimSet>> {
        self.dkim_cache.current.read().ok().and_then(|g| g.clone())
    }

    /// The configurations as they are stored now.
    pub async fn load_dkim(&self) -> Result<Arc<DkimSet>> {
        let _turn = self.dkim_cache.turn.lock().await;
        self.read_dkim().await
    }

    /// Picks up a change another process made: one row read, and the private keys only when it differs.
    pub async fn refresh_dkim(&self) -> Result<()> {
        let _turn = self.dkim_cache.turn.lock().await;
        let stored = self.dir_meta(KEY).await?.unwrap_or_default();
        if self.known_dkim().is_some_and(|s| s.revision == stored) {
            return Ok(());
        }
        self.read_dkim().await.map(drop)
    }

    /// Reads and caches the set. The caller has the turn.
    async fn read_dkim(&self) -> Result<Arc<DkimSet>> {
        let set = DkimSet::read(sqlx::query_as(ROWS).bind(KEY).bind(PRIVATE_KEYS).fetch_all(self.pool()).await?)?;
        // Said once: the server looks every minute.
        let damaged = set.damaged();
        if !damaged.is_empty() && self.known_dkim().is_none_or(|s| s.damaged() != damaged) {
            tracing::error!(keys = %damaged.join(", "), "stored DKIM private keys cannot be read and count as missing; Rotate-DkimSigningConfig -Force makes a new one");
        }
        Ok(self.cache_dkim(set))
    }

    /// Changes the configurations. `change` runs with the write lock held, so it cannot wait for anything; an error leaves
    /// everything as it is. The change is in force for this process at once.
    ///
    /// Damaged private keys stay as they are, unless the change puts another one in their place. When the whole record is
    /// damaged, only [`DkimSet::replace_active`] may change it; anything else that would is refused.
    ///
    /// A private key that the change removes or replaces is overwritten in the database file, and the log that still has it
    /// is emptied. Older backups and what the file system keeps are out of reach (see `docs/dkim.md`).
    pub async fn update_dkim<T>(&self, change: impl FnOnce(&mut DkimSet) -> Result<T>) -> Result<T> {
        let turn = self.dkim_cache.turn.lock().await;
        // What the setting is otherwise. Asked on a connection that never changes it: a caller that gave up halfway may have
        // left the write connection with the other value, and this update then puts it right.
        let usual: i64 = sqlx::query_scalar("PRAGMA secure_delete").fetch_one(self.pool()).await?;
        let mut tx = self.begin_write().await?;
        let mut set = DkimSet::read(sqlx::query_as(ROWS).bind(KEY).bind(PRIVATE_KEYS).fetch_all(&mut *tx).await?)?;
        let (configs, before, unreadable) = (set.configs.clone(), set.values(), set.unreadable);
        let out = change(&mut set)?;
        let keys = set.values();
        let rewrite = keys != before || set.unreadable != unreadable;
        if rewrite && set.unreadable {
            return Err(Error::Refused(UNREADABLE.into()));
        }
        if !rewrite && configs == set.configs {
            // What was read can still be newer than what this process knew: another one may have made the same change first.
            self.cache_dkim(set);
            return Ok(out);
        }
        set.revision = serde_json::to_string(&set.configs)?;
        // SQLite overwrites what these statements free. Only them: the rest of the store would pay with more writes.
        sqlx::query("PRAGMA secure_delete = ON").execute(&mut *tx).await?;
        let mut written = Ok(());
        // The private keys only when they change: a record that cannot be read stays what it is.
        for (key, value) in [(KEY, set.revision.clone())].into_iter().chain(rewrite.then_some((PRIVATE_KEYS, serde_json::to_string(&keys)?))) {
            if written.is_ok() {
                written = sqlx::query("INSERT INTO dir_meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value").bind(key).bind(value).execute(&mut *tx).await.map(drop);
            }
        }
        let restored = sqlx::query(match usual {
            0 => "PRAGMA secure_delete = OFF",
            2 => "PRAGMA secure_delete = FAST",
            _ => "PRAGMA secure_delete = ON",
        })
        .execute(&mut *tx)
        .await;
        written?;
        restored?;
        tx.commit().await?;
        let gone = (rewrite && unreadable) || before.iter().any(|(id, key)| keys.get(id) != Some(key));
        self.cache_dkim(set);
        drop(turn);
        if gone {
            self.empty_log().await;
        }
        Ok(out)
    }

    /// Writes the write-ahead log into the database file and cuts it to nothing, because it has the pages as they were before.
    /// That needs a moment without readers. Nobody is made to wait for it: a few tries, each of which gives up at once, on a
    /// connection of its own, since the others wait for a lock.
    async fn empty_log(&self) {
        use sqlx::ConnectOptions;
        let options = self.pool().connect_options().as_ref().clone().busy_timeout(Duration::ZERO);
        for wait in [0, 50, 200, 500] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let Ok(mut c) = options.connect().await else { continue };
            let busy = sqlx::query_scalar::<_, i64>("PRAGMA wal_checkpoint(TRUNCATE)").fetch_one(&mut c).await;
            let _ = sqlx::Connection::close(c).await;
            if matches!(busy, Ok(0)) {
                return;
            }
        }
        tracing::warn!("a DKIM private key was removed, but store.db-wal is in use and still has it until the log is emptied, at the latest when the server stops");
    }

    fn cache_dkim(&self, set: DkimSet) -> Arc<DkimSet> {
        let set = Arc::new(set);
        if let Ok(mut g) = self.dkim_cache.current.write() {
            *g = Some(set.clone());
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    fn public(record: &str) -> PublicKey {
        PublicKey { record: record.into(), bits: 2048, created: 100 }
    }

    fn private(s: &str) -> PrivateKey {
        PrivateKey::from_pkcs8(s.as_bytes().to_vec())
    }

    async fn add(store: &Store, domain: &str) -> SigningConfig {
        let mut c = SigningConfig::new(domain, public("one"));
        c.enabled = true;
        store.update_dkim(|s| s.add(c.clone(), private("first secret"))).await.unwrap();
        c
    }

    #[tokio::test]
    async fn a_change_is_cached_and_another_process_sees_it_after_a_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (Store::open(dir.path()).await.unwrap(), Store::open(dir.path()).await.unwrap());
        assert!(a.dkim().await.unwrap().configs.is_empty() && b.dkim().await.unwrap().configs.is_empty());
        b.refresh_dkim().await.unwrap();
        assert_eq!(b.dir_meta(KEY).await.unwrap(), None, "looking writes nothing");
        let c = add(&a, "Example.test").await;
        let set = a.dkim().await.unwrap();
        assert_eq!(set.signing("EXAMPLE.test").unwrap(), &c);
        assert!(set.signing("sub.example.test").is_none() && set.signing("test").is_none());
        assert_eq!(set.private_key(&c, Selector::Selector1), Some(&private("first secret")));
        assert!(b.dkim().await.unwrap().configs.is_empty(), "cached");
        b.refresh_dkim().await.unwrap();
        let seen = b.dkim().await.unwrap();
        assert_eq!(seen.private_key(seen.signing("example.test").unwrap(), Selector::Selector1), Some(&private("first secret")));
        // Nothing new: the same set stays.
        b.refresh_dkim().await.unwrap();
        assert!(Arc::ptr_eq(&seen, &b.dkim().await.unwrap()));
        assert!(matches!(a.update_dkim(|s| s.add(SigningConfig::new("EXAMPLE.TEST", public("x")), private("x"))).await, Err(Error::Conflict(_))));
    }

    /// The answer to the caller and what the process signs with come from the same rows.
    #[tokio::test]
    async fn a_change_that_another_process_made_first_is_known_here_too() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (Store::open(dir.path()).await.unwrap(), Store::open(dir.path()).await.unwrap());
        add(&a, "example.test").await;
        assert!(a.dkim().await.unwrap().signing("example.test").is_some());
        let off = async |store: &Store| store.update_dkim(|s| Ok(std::mem::replace(&mut s.configs[0].enabled, false))).await.unwrap();
        assert!(off(&b).await);
        assert!(!off(&a).await, "nothing left to change");
        assert!(a.dkim().await.unwrap().signing("example.test").is_none());
    }

    #[tokio::test]
    async fn a_rotation_completes_once_when_due_and_with_the_key_that_was_checked() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (Store::open(dir.path()).await.unwrap(), Store::open(dir.path()).await.unwrap());
        let guid = add(&a, "example.test").await.guid;
        assert!(!a.update_dkim(|s| Ok(s.complete_rotation(&guid, "one", i64::MAX))).await.unwrap(), "no rotation");
        // Two processes at once: one of them gets it.
        let rotate = |store: Store, n: &'static str| {
            let guid = guid.clone();
            async move { store.update_dkim(|s| Ok(s.begin_rotation(&guid, public(n), private(n), 1000))).await.unwrap() }
        };
        let (x, y) = tokio::join!(tokio::spawn(rotate(a.clone(), "two a")), tokio::spawn(rotate(b.clone(), "two b")));
        let (x, y) = (x.unwrap(), y.unwrap());
        assert!(x != y, "{x} {y}");
        let won = if x { "two a" } else { "two b" };
        let complete = async |record: &'static str, now: i64| a.update_dkim(|s| Ok(s.complete_rotation(&guid, record, now))).await.unwrap();
        assert!(!complete(won, 999).await, "not due");
        assert!(!complete("one", 1000).await, "another key than the one in DNS");
        let set = a.dkim().await.unwrap();
        assert_eq!((set.configs[0].active, set.configs[0].pending().unwrap().on), (Selector::Selector1, 1000));
        assert!(complete(won, 1000).await);
        assert!(!complete(won, 1000).await, "once");
        let set = b.load_dkim().await.unwrap();
        let c = &set.configs[0];
        assert!(c.active == Selector::Selector2 && c.pending().is_none() && c.rotation.is_some());
        assert_eq!(c.key(Selector::Selector1).unwrap().record, "one", "the old public key stays visible");
        assert_eq!((set.private_key(c, Selector::Selector1), set.private_key(c, Selector::Selector2)), (None, Some(&private(won))));
        // The next one goes back to selector1.
        assert!(rotate(b.clone(), "three").await);
        let set = b.dkim().await.unwrap();
        assert_eq!(set.configs[0].pending().map(|r| (r.from, r.to)), Some((Selector::Selector2, Selector::Selector1)));
    }

    #[tokio::test]
    async fn a_private_key_is_in_no_text_but_its_own_record() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        add(&store, "example.test").await;
        let encoded = STANDARD.encode("first secret");
        let shown = format!("{:?} {:?}", store.dkim().await.unwrap(), private("first secret"));
        assert!(shown.contains("PrivateKey(..)") && !shown.contains(&encoded) && !shown.contains("first secret") && !shown.contains("102, 105"), "{shown}");
        assert!(!store.dir_meta(KEY).await.unwrap().unwrap().contains(&encoded));
        assert!(store.dir_meta(PRIVATE_KEYS).await.unwrap().unwrap().contains(&encoded));
    }

    /// Puts `record` in the place of the private keys, as bytes.
    async fn damage(store: &Store, record: &[u8]) {
        sqlx::query("UPDATE dir_meta SET value = CAST(? AS TEXT) WHERE key = ?").bind(record).bind(PRIVATE_KEYS).execute(store.writer()).await.unwrap();
    }

    async fn stored(store: &Store) -> Vec<u8> {
        sqlx::query_scalar::<_, Vec<u8>>("SELECT CAST(value AS BLOB) FROM dir_meta WHERE key = ?").bind(PRIVATE_KEYS).fetch_one(store.pool()).await.unwrap()
    }

    #[tokio::test]
    async fn a_damaged_private_key_counts_as_missing_and_stays_until_another_replaces_it() {
        let encoded = STANDARD.encode("first secret");
        for entry in ["\"KEY!\"", "[\"KEY\"]", "\"\""] {
            let dir = tempfile::tempdir().unwrap();
            let store = quiet(dir.path()).await;
            let (a, b) = (add(&store, "a.test").await, add(&store, "b.test").await);
            let entry = entry.replace("KEY", &encoded);
            damage(&store, format!("{{\"{}/selector1\":\"{}\",\"{}/selector1\":{entry},\"x\":\"?\"}}", b.guid, STANDARD.encode("good secret"), a.guid).as_bytes()).await;
            let set = store.load_dkim().await.unwrap();
            assert_eq!((set.private_key(&a, Selector::Selector1), set.private_key(&b, Selector::Selector1)), (None, Some(&private("good secret"))), "{entry}");
            assert!(set.is_damaged(&a, Selector::Selector1) && !set.is_damaged(&b, Selector::Selector1) && !set.is_damaged(&b, Selector::Selector2));
            let mut named = set.damaged();
            named.sort();
            assert_eq!(named, ["one of no known domain", "selector1 of a.test"]);
            assert!(!format!("{set:?}").contains(&encoded), "{set:?}");
            // Changes of settings and of other keys.
            store.update_dkim(|s| { s.configs[0].admin_display_name = "x".into(); Ok(()) }).await.unwrap();
            assert!(store.update_dkim(|s| Ok(s.begin_rotation(&b.guid, public("two"), private("second secret"), 0))).await.unwrap());
            add(&store, "c.test").await;
            let now: serde_json::Value = serde_json::from_slice(&stored(&store).await).unwrap();
            assert_eq!(now[format!("{}/selector1", a.guid)], serde_json::from_str::<serde_json::Value>(&entry).unwrap(), "{now}");
            assert_eq!(now.as_object().unwrap().len(), 5, "{now}");
            // The repair.
            assert!(store.update_dkim(|s| Ok(s.replace_active(&a.guid, public("new"), private("new secret")))).await.unwrap());
            let set = store.load_dkim().await.unwrap();
            assert!(set.damaged().is_empty() && set.private_key(&a, Selector::Selector1) == Some(&private("new secret")) && set.private_key(&b, Selector::Selector2).is_some(), "{set:?}");
            assert!(std::fs::read(dir.path().join("store.db-wal")).unwrap().is_empty(), "the damaged entry had a key in it");
        }
    }

    #[tokio::test]
    async fn a_record_that_is_damaged_as_a_whole_is_only_overwritten_by_a_repair() {
        let encoded = STANDARD.encode("first secret");
        for damaged in [format!("{{\"x\":\"{encoded}").into_bytes(), format!("[\"{encoded}\"]").into_bytes(), vec![], vec![b'{', 0xff]] {
            let dir = tempfile::tempdir().unwrap();
            let store = quiet(dir.path()).await;
            let (a, b) = (add(&store, "a.test").await, add(&store, "b.test").await);
            damage(&store, &damaged).await;
            let set = store.load_dkim().await.unwrap();
            assert!(set.unreadable() && set.is_damaged(&a, Selector::Selector1) && set.private_key(&b, Selector::Selector1).is_none());
            assert!(!format!("{set:?}").contains(&encoded), "{set:?}");
            // A new domain would write the record.
            let e = store.update_dkim(|s| s.add(SigningConfig::new("c.test", public("x")), private("x"))).await.unwrap_err().to_string();
            assert!(e.contains("Rotate-DkimSigningConfig -Force") && !e.contains(&encoded), "{e}");
            assert!(store.update_dkim(|s| Ok(s.begin_rotation(&a.guid, public("x"), private("x"), 0))).await.is_err());
            assert_eq!(store.load_dkim().await.unwrap().configs.len(), 2);
            // Turning signing off touches the settings alone.
            store.update_dkim(|s| { s.configs[0].enabled = false; Ok(()) }).await.unwrap();
            assert_eq!(stored(&store).await, damaged);
            assert!(!store.load_dkim().await.unwrap().configs[0].enabled);
            assert!(store.update_dkim(|s| Ok(s.replace_active(&a.guid, public("new"), private("new secret")))).await.unwrap());
            let set = store.load_dkim().await.unwrap();
            assert!(!set.unreadable() && set.private_key(&a, Selector::Selector1) == Some(&private("new secret")) && !set.is_damaged(&b, Selector::Selector1), "{set:?}");
            assert!(std::fs::read(dir.path().join("store.db-wal")).unwrap().is_empty(), "the damaged record had a key in it");
        }
    }

    #[tokio::test]
    async fn a_key_that_the_check_refuses_counts_as_damaged_and_is_written_back_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let store = quiet(dir.path()).await;
        let (a, b) = (add(&store, "a.test").await, add(&store, "b.test").await);
        let before = stored(&store).await;
        let mut set = (*store.load_dkim().await.unwrap()).clone();
        set.check(Some(&a.guid), |k, record| *k == private("first secret") && record != "one");
        assert!(set.is_damaged(&a, Selector::Selector1) && set.private_key(&a, Selector::Selector1).is_none() && set.private_key(&b, Selector::Selector1).is_some());
        store.update_dkim(|s| { s.check(None, |_, _| false); s.configs[0].enabled = false; Ok(()) }).await.unwrap();
        assert_eq!(stored(&store).await, before);
        // Only now is there room for another key.
        assert!(!store.update_dkim(|s| Ok(s.replace_active(&a.guid, public("new"), private("new")))).await.unwrap());
        assert!(store.update_dkim(|s| { s.check(None, |_, _| false); Ok(s.replace_active(&a.guid, public("new"), private("new"))) }).await.unwrap());
    }

    /// A poll that read the records just before a cmdlet changed them must not bring the old set back: after a theft the old key
    /// would go on signing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_older_read_does_not_replace_a_newer_set() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        add(&store, "example.test").await;
        let polls: Vec<_> = (0..4)
            .map(|i| {
                let store = store.clone();
                tokio::spawn(async move {
                    loop {
                        if i % 2 == 0 { store.refresh_dkim().await.unwrap() } else { store.load_dkim().await.map(drop).unwrap() }
                        tokio::task::yield_now().await;
                    }
                })
            })
            .collect();
        for n in 1..=150 {
            store.update_dkim(|s| { s.configs[0].changed = n; Ok(()) }).await.unwrap();
            for _ in 0..20 {
                assert_eq!(store.dkim().await.unwrap().configs[0].changed, n);
                tokio::task::yield_now().await;
            }
        }
        polls.iter().for_each(|p| p.abort());
    }

    #[tokio::test]
    async fn a_store_that_cannot_be_read_and_damaged_configurations_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let store = quiet(dir.path()).await;
        add(&store, "example.test").await;
        store.set_dir_meta(KEY, Some("[")).await.unwrap();
        assert!(matches!(store.load_dkim().await, Err(Error::Invalid(_))));
        assert!(matches!(store.update_dkim(|_| Ok(())).await, Err(Error::Invalid(_))));
        assert_eq!(store.dir_meta(KEY).await.unwrap().unwrap(), "[");
        sqlx::query("ALTER TABLE dir_meta RENAME TO gone").execute(store.writer()).await.unwrap();
        assert!(matches!(store.load_dkim().await, Err(Error::Db(_))));
        assert!(matches!(store.update_dkim(|_| Ok(())).await, Err(Error::Db(_))));
    }

    #[tokio::test]
    async fn a_refused_change_leaves_everything() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        add(&store, "example.test").await;
        let r: Result<()> = store
            .update_dkim(|s| {
                s.configs.clear();
                Err(Error::Refused("no".into()))
            })
            .await;
        assert!(r.is_err());
        assert_eq!((store.dkim().await.unwrap().configs.len(), store.load_dkim().await.unwrap().configs.len()), (1, 1));
    }

    #[tokio::test]
    async fn a_waiting_key_can_be_replaced_and_its_record_completes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let guid = add(&store, "example.test").await.guid;
        store
            .update_dkim(|s| {
                assert!(!s.replace_pending(&guid, public("x"), private("x"), 1), "nothing waits");
                assert!(s.begin_rotation(&guid, public("two"), private("second secret"), 1000));
                // Whether the key before is there does not matter.
                s.keys.remove(&format!("{guid}/selector2"));
                assert!(s.replace_pending(&guid, public("three"), private("third secret"), 2000));
                assert!(!s.complete_rotation(&guid, "two", i64::MAX), "the record of the key that was replaced");
                assert!(!s.complete_rotation(&guid, "three", 1999), "the time starts again");
                let c = s.configs[0].clone();
                assert_eq!((c.active, c.enabled, c.pending().map(|r| (r.to, r.on))), (Selector::Selector1, true, Some((Selector::Selector2, 2000))));
                assert!(s.complete_rotation(&guid, "three", 2000));
                let c = &s.configs[0];
                assert_eq!((c.active, s.private_key(c, c.active)), (Selector::Selector2, Some(&private("third secret"))));
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_key_that_is_gone_is_replaced_and_nothing_signs_until_it_is_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let guid = add(&store, "example.test").await.guid;
        store
            .update_dkim(|s| {
                assert!(s.begin_rotation(&guid, public("two"), private("second secret"), 1000));
                assert!(!s.replace_active(&guid, public("x"), private("x")), "the key is there");
                s.keys.remove(&format!("{guid}/selector1"));
                assert!(s.replace_active(&guid, public("three"), private("third secret")));
                let c = &s.configs[0];
                assert!(!c.enabled && c.rotation.is_none() && c.active == Selector::Selector1 && s.signing("example.test").is_none());
                assert_eq!((c.key(Selector::Selector1), c.key(Selector::Selector2)), (Some(&public("three")), None), "the key that waited is forgotten, and its record");
                assert!(s.keys.len() == 1 && s.private_key(c, Selector::Selector1) == Some(&private("third secret")));
                Ok(())
            })
            .await
            .unwrap();
    }

    /// A store without tasks of its own, which could be reading while the log is emptied.
    async fn quiet(dir: &std::path::Path) -> Store {
        Store::open_with(dir, crate::StoreOptions { no_background_index: true, no_recoverable_items_purge: true, ..Default::default() }).await.unwrap()
    }

    /// A private key of the real size that no other looks like.
    fn sized(seed: u32) -> PrivateKey {
        PrivateKey((0..305u32).flat_map(|i| (i + 1).wrapping_mul(0x9e37_79b9).wrapping_add(seed.wrapping_mul(0x85eb_ca6b)).to_le_bytes()).collect())
    }

    /// Which pieces of the key the files of the store still have.
    fn traces(dir: &std::path::Path, key: &PrivateKey) -> Vec<(&'static str, usize)> {
        let text = STANDARD.encode(&key.0);
        let mut found = vec![];
        for file in ["store.db", "store.db-wal"] {
            let raw = std::fs::read(dir.join(file)).unwrap();
            found.extend((0..text.len() - 32).step_by(32).filter(|i| raw.windows(32).any(|w| w == &text.as_bytes()[*i..i + 32])).map(|i| (file, i)));
        }
        found
    }

    #[tokio::test]
    async fn a_private_key_that_was_removed_or_replaced_is_not_in_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = quiet(dir.path()).await;
        let mut guids = vec![];
        for (n, domain) in ["a.test", "b.test", "c.test"].into_iter().enumerate() {
            let c = SigningConfig::new(domain, public("one"));
            guids.push(c.guid.clone());
            store.update_dkim(|s| s.add(c, sized(n as u32))).await.unwrap();
        }
        // Both in the file and in the log, as in a server that runs for a while.
        sqlx::query("PRAGMA wal_checkpoint(PASSIVE)").execute(store.pool()).await.unwrap();
        store.update_dkim(|s| Ok(s.begin_rotation(&guids[1], public("two"), sized(10), 0))).await.unwrap();
        let file = |k: u32| traces(dir.path(), &sized(k)).iter().map(|t| t.0).collect::<std::collections::BTreeSet<_>>().len();
        assert_eq!((file(1), file(10)), (2, 1), "the search finds what is there");
        assert!(store.update_dkim(|s| Ok(s.replace_pending(&guids[1], public("three"), sized(11), 0))).await.unwrap());
        assert_eq!(traces(dir.path(), &sized(10)), [], "replaced");
        assert!(store.update_dkim(|s| Ok(s.complete_rotation(&guids[1], "three", 1))).await.unwrap());
        assert_eq!(traces(dir.path(), &sized(1)), [], "removed");
        for k in [0, 2, 11] {
            assert!(file(k) > 0, "key {k} is in use");
        }
    }

    #[tokio::test]
    async fn a_reader_does_not_delay_a_key_change() {
        let dir = tempfile::tempdir().unwrap();
        let store = quiet(dir.path()).await;
        let guid = add(&store, "example.test").await.guid;
        store.update_dkim(|s| Ok(s.begin_rotation(&guid, public("two"), private("second secret"), 0))).await.unwrap();
        let mut reader = store.pool().begin().await.unwrap();
        let _: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM dir_meta").fetch_one(&mut *reader).await.unwrap();
        let started = std::time::Instant::now();
        assert!(store.update_dkim(|s| Ok(s.complete_rotation(&guid, "two", 1))).await.unwrap());
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        let active = |s: &DkimSet| s.configs[0].active;
        assert_eq!((active(&store.dkim().await.unwrap()), active(&store.load_dkim().await.unwrap())), (Selector::Selector2, Selector::Selector2));
    }

    #[tokio::test]
    async fn only_the_write_of_the_keys_is_secure() {
        let dir = tempfile::tempdir().unwrap();
        let store = quiet(dir.path()).await;
        let secure = async || {
            let mut tx = store.begin_write().await.unwrap();
            sqlx::query_scalar::<_, i64>("PRAGMA secure_delete").fetch_one(&mut *tx).await.unwrap()
        };
        let usual = secure().await;
        // What the setting is while the record is written, seen by a trigger.
        sqlx::raw_sql("CREATE TABLE seen (v INTEGER); CREATE TRIGGER see AFTER INSERT ON dir_meta WHEN new.key = 'dkim_private_keys' BEGIN INSERT INTO seen SELECT secure_delete FROM pragma_secure_delete; END")
            .execute(store.writer())
            .await
            .unwrap();
        add(&store, "example.test").await;
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT v FROM seen").fetch_all(store.pool()).await.unwrap(), [1]);
        assert_eq!(secure().await, usual);
        // Also when the write fails.
        sqlx::raw_sql("CREATE TRIGGER refuse BEFORE UPDATE ON dir_meta WHEN new.key = 'dkim_private_keys' BEGIN SELECT RAISE(ABORT, 'no'); END").execute(store.writer()).await.unwrap();
        assert!(store.update_dkim(|s| { s.configs[0].enabled = false; s.add(SigningConfig::new("b.test", public("x")), private("x")) }).await.is_err());
        assert_eq!(secure().await, usual);
        assert!(store.load_dkim().await.unwrap().configs[0].enabled, "rolled back");
    }
}
