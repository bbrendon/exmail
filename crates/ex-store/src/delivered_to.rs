//! Duplicate delivery detection: a message already delivered to a mailbox (same Message-ID, same Date) is not stored again.

use crate::store::Summary;
use crate::{Error, Flags, Item, Result, Store};
use chrono::{DateTime, TimeDelta, Utc};

/// How long a message is remembered, counted from its Date.
const CLEANUP_RANGE: TimeDelta = TimeDelta::days(7);
/// A message dated further ahead than this is not remembered.
const DRIFT_THRESHOLD: TimeDelta = TimeDelta::days(7);

/// Where a second copy of a message counts as a duplicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateScope {
    /// Anywhere in the mailbox, whatever folder the first copy went to.
    Mailbox,
    /// In the same public folder: the folders of a public folder mailbox are recipients of their own.
    Folder,
}

/// The key of a delivered message.
pub(crate) struct Delivered {
    submit_time: DateTime<Utc>,
    hash: i64,
}

impl Delivered {
    /// `None` for a message that cannot be told from another: no Message-ID, or no Date (Exchange then takes the time of
    /// delivery, which no other copy has).
    pub(crate) fn of(summary: &Summary, folder_id: i64, scope: DuplicateScope) -> Option<Self> {
        let id = summary.message_id.as_deref().filter(|m| !m.is_empty())?;
        let folder = if scope == DuplicateScope::Folder { folder_id } else { 0 };
        Some(Self { submit_time: summary.date?, hash: hash(id, folder) })
    }

    /// Remembers the message in the transaction that stores it; `false` if it was delivered before.
    pub(crate) async fn record(&self, tx: &mut sqlx::SqliteConnection, account_id: i64) -> Result<bool> {
        if self.submit_time > Utc::now() + DRIFT_THRESHOLD {
            tracing::warn!(account = account_id, date = %self.submit_time, "a delivered message is dated too far ahead to detect a second copy");
            return Ok(true);
        }
        let n = sqlx::query("INSERT OR IGNORE INTO delivered_to (account_id, submit_time, message_id_hash) VALUES (?, ?, ?)")
            .bind(account_id)
            .bind(self.submit_time.timestamp())
            .bind(self.hash)
            .execute(tx)
            .await?
            .rows_affected();
        Ok(n > 0)
    }
}

/// CRC-64 (reflected ECMA polynomial) over the UTF-16 units of the Message-ID, started with the folder.
// `num >>= 1` on a C# long keeps the sign, as on an i64 here.
fn hash(message_id: &str, folder: i64) -> i64 {
    let mut num = folder;
    for unit in message_id.encode_utf16() {
        num ^= i64::from(unit);
        for _ in 0..8 {
            let low = num & 1;
            num >>= 1;
            if low != 0 {
                num ^= -3_932_672_073_523_589_310;
            }
        }
    }
    num
}

impl Store {
    /// Stores a delivered message, unless this mailbox (or public folder) already got it: [`Error::DuplicateDelivery`].
    /// `other` is the Focused / Other classification of an Inbox delivery ([`Store::append_message_classified`]).
    #[allow(clippy::too_many_arguments)]
    pub async fn deliver_message(&self, account_id: i64, folder_id: i64, raw: &[u8], flags: Flags, keywords: &[String], other: bool, scope: DuplicateScope) -> Result<Item> {
        let props = other.then(|| serde_json::json!({ crate::focused::PROP: 1 }));
        self.append_message_inner(account_id, folder_id, raw, flags, keywords, None, false, props, Some(scope), crate::store::Origin::Delivered).await
    }

    /// Forgets the deliveries of messages dated more than seven days ago. Run daily.
    pub async fn clean_delivered_to(&self, now: DateTime<Utc>) -> Result<u64> {
        Ok(sqlx::query("DELETE FROM delivered_to WHERE submit_time <= ?")
            .bind((now - CLEANUP_RANGE).timestamp())
            .execute(self.writer())
            .await?
            .rows_affected())
    }
}

/// The refused copy's file, already written, is left to the garbage collector.
pub(crate) async fn refuse(mut tx: crate::writer::WriteTx, hash: &str) -> Result<Error> {
    sqlx::query("INSERT OR REPLACE INTO blob_orphan (hash, at) VALUES (?, ?)").bind(hash).bind(Utc::now().timestamp()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Error::DuplicateDelivery)
}

#[cfg(test)]
mod tests {
    use super::hash;

    #[test]
    fn hash_depends_on_id_case_and_folder() {
        assert_eq!(hash("", 0), 0);
        assert_eq!(hash("a@x", 0), hash("a@x", 0));
        assert_ne!(hash("a@x", 0), hash("A@x", 0));
        assert_ne!(hash("a@x", 0), hash("a@x", 7));
    }
}
