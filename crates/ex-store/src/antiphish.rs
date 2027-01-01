//! The anti-phish policy (`Get-/Set-AntiPhishPolicy`): whether incoming mail is checked with SPF, DKIM and DMARC, and what
//! happens to mail that fails.
//!
//! There is one policy. It is one record of `dir_meta`, written by the first `Set-AntiPhishPolicy`; without the record the
//! policy is [`AntiPhishPolicy::default`], which checks nothing. The [`Store`](crate::Store) caches it, so that a message
//! costs no database read.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};

/// The `dir_meta` key of the policy.
pub const KEY: &str = "anti_phish_policy";

/// What happens to mail that fails DMARC when the author's domain has `p=reject`. With `p=quarantine` it always goes to Junk
/// Email.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DmarcAction {
    /// Into the Junk Email folder of the recipient.
    MoveToJmf,
    #[default]
    Reject,
}

impl DmarcAction {
    pub fn name(self) -> &'static str {
        match self {
            DmarcAction::MoveToJmf => "MoveToJmf",
            DmarcAction::Reject => "Reject",
        }
    }
}

/// A field added later needs `#[serde(default)]`, or the records from before it cannot be read and the server takes no mail.
/// `enabled` and `honor_dmarc_policy` were there from the start and have none: a record without them is damaged, and filling
/// them in would turn the protection off in silence. Fields this version does not know are passed over, so that going back to
/// it does not stop the mail either.
///
/// The [`Default`] checks nothing until an administrator says so: an update must not start to refuse mail by itself.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AntiPhishPolicy {
    #[serde(default)]
    pub admin_display_name: String,
    /// Incoming mail is checked, and the results are written into it.
    pub enabled: bool,
    /// The policy of the author's domain is followed. Otherwise nothing but the header comes of the checks.
    pub honor_dmarc_policy: bool,
    #[serde(default)]
    pub dmarc_reject_action: DmarcAction,
    /// When a cmdlet changed it last; `None` while nobody has.
    #[serde(default)]
    pub changed: Option<i64>,
}

/// The policy and the record it was read from (the poll compares them).
#[derive(Debug)]
struct Cached {
    policy: Arc<AntiPhishPolicy>,
    record: Option<Vec<u8>>,
}

/// The cell the store keeps the current policy in.
#[derive(Debug, Default)]
pub(crate) struct Cell {
    current: RwLock<Option<Cached>>,
    /// Held from reading or writing the record until `current` is set, so that what was read earlier never replaces what was
    /// read or written later. A message takes the current policy without it.
    turn: tokio::sync::Mutex<()>,
}

pub(crate) type Cache = Arc<Cell>;

/// The record. As bytes, so that one that is no text is a damaged record, which a cmdlet can replace, and not a store that
/// cannot be read.
const ROW: &str = "SELECT CAST(value AS BLOB) FROM dir_meta WHERE key = ?";

/// Without a record: the default. The error of a damaged one names the way out and does not show what is in it.
fn read(record: Option<&[u8]>) -> Result<AntiPhishPolicy> {
    let Some(r) = record else { return Ok(AntiPhishPolicy::default()) };
    let parsed = match std::str::from_utf8(r) {
        Ok(text) => serde_json::from_str(text).map_err(|e| e.column()),
        Err(e) => Err(e.valid_up_to() + 1),
    };
    parsed.map_err(|column| {
        Error::Invalid(format!(
            "the stored anti-phish policy is damaged (column {column}), so nobody knows whether incoming mail is to be checked. Run this to replace it: Set-AntiPhishPolicy -Identity \"AntiPhish Default\" -Enabled $true -HonorDmarcPolicy $true (or $false for either), with the other settings you want."
        ))
    })
}

impl crate::Store {
    /// The policy as this process knows it, read from the store the first time only. A record that cannot be read later on
    /// leaves the last known policy in force, so this fails only in a process that never knew one.
    pub async fn anti_phish_policy(&self) -> Result<Arc<AntiPhishPolicy>> {
        match self.known_anti_phish_policy() {
            Some(p) => Ok(p),
            None => self.load_anti_phish_policy().await,
        }
    }

    fn known_anti_phish_policy(&self) -> Option<Arc<AntiPhishPolicy>> {
        self.anti_phish_cache.current.read().ok().and_then(|g| g.as_ref().map(|c| c.policy.clone()))
    }

    async fn anti_phish_record(&self) -> Result<Option<Vec<u8>>> {
        Ok(sqlx::query_scalar(ROW).bind(KEY).fetch_optional(self.pool()).await?)
    }

    /// The policy as it is stored now.
    pub async fn load_anti_phish_policy(&self) -> Result<Arc<AntiPhishPolicy>> {
        let _turn = self.anti_phish_cache.turn.lock().await;
        let record = self.anti_phish_record().await?;
        let policy = read(record.as_deref())?;
        Ok(self.cache_anti_phish_policy(policy, record))
    }

    /// Picks up a change another process made: one row read.
    pub async fn refresh_anti_phish_policy(&self) -> Result<()> {
        let _turn = self.anti_phish_cache.turn.lock().await;
        let record = self.anti_phish_record().await?;
        if self.anti_phish_cache.current.read().is_ok_and(|g| g.as_ref().is_some_and(|c| c.record == record)) {
            return Ok(());
        }
        let policy = read(record.as_deref())?;
        self.cache_anti_phish_policy(policy, record);
        Ok(())
    }

    /// Changes the policy. `change` runs with the write lock held, so it cannot wait for anything; an error leaves everything as
    /// it is. The change is in force for this process at once.
    ///
    /// `change` gets the error when the record is damaged: it may replace such a record, since a server that starts with it
    /// accepts no mail from outside.
    pub async fn update_anti_phish_policy<T>(&self, change: impl FnOnce(Result<AntiPhishPolicy>) -> Result<(AntiPhishPolicy, T)>) -> Result<T> {
        let _turn = self.anti_phish_cache.turn.lock().await;
        let mut tx = self.begin_write().await?;
        let record: Option<Vec<u8>> = sqlx::query_scalar(ROW).bind(KEY).fetch_optional(&mut *tx).await?;
        let (policy, out) = change(read(record.as_deref()))?;
        let record = serde_json::to_string(&policy)?;
        sqlx::query("INSERT INTO dir_meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value").bind(KEY).bind(&record).execute(&mut *tx).await?;
        tx.commit().await?;
        self.cache_anti_phish_policy(policy, Some(record.into_bytes()));
        Ok(out)
    }

    fn cache_anti_phish_policy(&self, policy: AntiPhishPolicy, record: Option<Vec<u8>>) -> Arc<AntiPhishPolicy> {
        let policy = Arc::new(policy);
        if let Ok(mut g) = self.anti_phish_cache.current.write() {
            *g = Some(Cached { policy: policy.clone(), record });
        }
        policy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Store;

    async fn change(store: &Store, f: impl FnOnce(AntiPhishPolicy) -> AntiPhishPolicy) {
        store.update_anti_phish_policy(|p| Ok((f(p?), ()))).await.unwrap();
    }

    async fn enable(store: &Store, enabled: bool) {
        change(store, |p| AntiPhishPolicy { enabled, ..p }).await;
    }

    #[tokio::test]
    async fn a_change_is_cached_and_another_process_sees_it_after_a_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (Store::open(dir.path()).await.unwrap(), Store::open(dir.path()).await.unwrap());
        assert_eq!(*b.anti_phish_policy().await.unwrap(), AntiPhishPolicy::default());
        b.refresh_anti_phish_policy().await.unwrap();
        assert_eq!(b.dir_meta(KEY).await.unwrap(), None, "looking writes nothing");
        enable(&a, true).await;
        assert!(a.anti_phish_policy().await.unwrap().enabled);
        assert!(!b.anti_phish_policy().await.unwrap().enabled, "cached");
        b.refresh_anti_phish_policy().await.unwrap();
        let seen = b.anti_phish_policy().await.unwrap();
        assert!(seen.enabled);
        // Nothing new: the same policy stays.
        b.refresh_anti_phish_policy().await.unwrap();
        assert!(Arc::ptr_eq(&seen, &b.anti_phish_policy().await.unwrap()));
    }

    #[tokio::test]
    async fn the_last_known_policy_outlives_a_record_that_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        enable(&store, true).await;
        store.set_dir_meta(KEY, Some("{\"enabled\":1}")).await.unwrap();
        assert!(store.refresh_anti_phish_policy().await.is_err());
        assert!(store.load_anti_phish_policy().await.is_err());
        assert!(store.anti_phish_policy().await.unwrap().enabled);
        // A process that never knew a policy does not make one up.
        let other = Store::open(dir.path()).await.unwrap();
        assert!(other.anti_phish_policy().await.is_err());
        // What an older version refuses to guess it does not overwrite either, unless the change says so.
        assert!(other.update_anti_phish_policy(|p| Ok((p?, ()))).await.is_err());
        assert_eq!(other.dir_meta(KEY).await.unwrap().unwrap(), "{\"enabled\":1}");
        other.update_anti_phish_policy(|p| Ok((AntiPhishPolicy { honor_dmarc_policy: p.is_err(), ..Default::default() }, ()))).await.unwrap();
        assert!(other.anti_phish_policy().await.unwrap().honor_dmarc_policy);
        store.refresh_anti_phish_policy().await.unwrap();
        assert!(!store.anti_phish_policy().await.unwrap().enabled);
    }

    #[tokio::test]
    async fn records_of_other_versions_are_read_but_protection_is_not_guessed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let on = AntiPhishPolicy { enabled: true, honor_dmarc_policy: true, ..Default::default() };
        // Older: without the fields that have a default. Newer: with one that is not known here.
        for record in [r#"{"enabled":true,"honor_dmarc_policy":true}"#, r#"{"enabled":true,"honor_dmarc_policy":true,"later":{"x":1}}"#] {
            store.set_dir_meta(KEY, Some(record)).await.unwrap();
            assert_eq!(*store.load_anti_phish_policy().await.unwrap(), on, "{record}");
        }
        for record in ["{}", r#"{"enabled":true}"#, r#"{"honor_dmarc_policy":true}"#, r#"{"enabled":true,"honor_dmarc_policy":true,"dmarc_reject_action":"\u001b[2J"}"#] {
            store.set_dir_meta(KEY, Some(record)).await.unwrap();
            let e = store.load_anti_phish_policy().await.unwrap_err().to_string();
            assert!(e.contains("Set-AntiPhishPolicy") && e.contains("-Enabled $true") && !e.contains(char::is_control), "{record}: {e:?}");
        }
    }

    /// Bytes that are no text, in a column of either type, are a damaged record like any other: a change can replace them. A
    /// record of the wrong type that can be read is read.
    #[tokio::test]
    async fn a_record_that_is_no_text_can_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        for damage in [
            "UPDATE dir_meta SET value = X'7BFF' WHERE key = ?",
            "UPDATE dir_meta SET value = CAST(X'7BFF' AS TEXT) WHERE key = ?",
            "UPDATE dir_meta SET value = X'00' WHERE key = ?",
        ] {
            enable(&store, true).await;
            sqlx::query(damage).bind(KEY).execute(store.writer()).await.unwrap();
            let started = Store::open(dir.path()).await.unwrap();
            for e in [started.load_anti_phish_policy().await.map(drop), started.refresh_anti_phish_policy().await, started.update_anti_phish_policy(|p| Ok((p?, ()))).await] {
                assert!(matches!(&e, Err(Error::Invalid(t)) if t.contains("damaged")), "{damage}: {e:?}");
            }
            assert!(store.refresh_anti_phish_policy().await.is_err() && store.anti_phish_policy().await.unwrap().enabled, "{damage}: the last known one stays");
            started.update_anti_phish_policy(|p| Ok((AntiPhishPolicy { honor_dmarc_policy: p.is_err(), ..Default::default() }, ()))).await.unwrap();
            store.refresh_anti_phish_policy().await.unwrap();
            assert!(store.anti_phish_policy().await.unwrap().honor_dmarc_policy, "{damage}");
        }
        sqlx::query("UPDATE dir_meta SET value = CAST(? AS BLOB) WHERE key = ?").bind(r#"{"enabled":true,"honor_dmarc_policy":false}"#).bind(KEY).execute(store.writer()).await.unwrap();
        assert!(store.load_anti_phish_policy().await.unwrap().enabled);
    }

    /// A poll that read the record just before a cmdlet changed it must not bring the old policy back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_older_read_does_not_replace_a_newer_policy() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let polls: Vec<_> = (0..4)
            .map(|i| {
                let store = store.clone();
                tokio::spawn(async move {
                    loop {
                        if i % 2 == 0 { store.refresh_anti_phish_policy().await.unwrap() } else { store.load_anti_phish_policy().await.map(drop).unwrap() }
                        tokio::task::yield_now().await;
                    }
                })
            })
            .collect();
        for n in 1..=150 {
            change(&store, |p| AntiPhishPolicy { changed: Some(n), ..p }).await;
            for _ in 0..20 {
                assert_eq!(store.anti_phish_policy().await.unwrap().changed, Some(n));
                tokio::task::yield_now().await;
            }
        }
        polls.iter().for_each(|p| p.abort());
    }
}
