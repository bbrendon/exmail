//! Conversation lookups by the stored `item.conv_id` (see migration 0018 and [`crate::conversation`]).
//!
//! The column is only an accelerator: rows written before the migration (or whose subject changed) have it NULL until
//! the background backfill reaches them, and every call here also looks at those rows and hashes their subject, so the
//! answer is the one of hashing every subject of the mailbox.

use crate::{Flags, Item, ItemTimes, Result, Store};
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::time::Duration;

/// The few columns of a message that listing the conversations of a folder needs.
#[derive(Debug, Clone)]
pub struct ConvHead {
    pub id: i64,
    pub conv: [u8; 16],
    pub received_at: DateTime<Utc>,
    pub item_class: String,
    pub flags: Flags,
}

/// Which messages of a folder a conversation listing counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvView {
    All,
    Unread,
    Flagged,
}

const BATCH: i64 = 200;

impl Store {
    /// Every item (not hidden/associated) of the mailbox that belongs to the conversation `conv`, in any folder.
    /// The caller applies its own folder scope. Order is unspecified.
    pub async fn items_by_conversation(
        &self,
        account_id: i64,
        conv: &[u8; 16],
    ) -> Result<Vec<Item>> {
        Ok(self
            .items_by_conversations(account_id, &[*conv])
            .await?
            .remove(conv)
            .unwrap_or_default())
    }

    /// [`Store::items_by_conversation`] for several conversations (one look at the rows without a stored id).
    pub async fn items_by_conversations(
        &self,
        account_id: i64,
        convs: &[[u8; 16]],
    ) -> Result<HashMap<[u8; 16], Vec<Item>>> {
        let mut out: HashMap<[u8; 16], Vec<Item>> = HashMap::new();
        for conv in convs {
            let rows: Vec<Item> = sqlx::query_as(concat!(
                "SELECT ",
                item_columns!(),
                " FROM item WHERE account_id = ? AND conv_id = ? AND (flags & 64) = 0"
            ))
            .bind(account_id)
            .bind(conv.to_vec())
            .fetch_all(self.pool())
            .await?;
            out.insert(*conv, rows);
        }
        // Rows the backfill has not reached yet.
        let pending: Vec<(i64, String)> = sqlx::query_as("SELECT id, subject FROM item WHERE account_id = ? AND conv_id IS NULL AND (flags & 64) = 0").bind(account_id).fetch_all(self.pool()).await?;
        let mut wanted: HashMap<i64, [u8; 16]> = HashMap::new();
        for (id, subject) in pending {
            let c = crate::conversation::id(&subject);
            if out.contains_key(&c) {
                wanted.insert(id, c);
            }
        }
        if !wanted.is_empty() {
            let ids: Vec<i64> = wanted.keys().copied().collect();
            let more: Vec<Item> = sqlx::query_as(concat!("SELECT ", item_columns!(), " FROM item WHERE +account_id = ? AND id IN (SELECT value FROM json_each(?)) AND (flags & 64) = 0"))
                .bind(account_id)
                .bind(serde_json::to_string(&ids)?)
                .fetch_all(self.pool())
                .await?;
            for it in more {
                if let Some(c) = wanted.get(&it.id) {
                    out.entry(*c).or_default().push(it);
                }
            }
        }
        crate::store::count_rows(out.values().map(Vec::len).sum());
        Ok(out)
    }

    /// The conversation, class and flags of every non-hidden item of a folder, read from an index alone.
    /// `None` when some item of the folder has no stored conversation yet (the caller then lists the folder itself).
    pub async fn folder_conversation_heads(
        &self,
        account_id: i64,
        folder_id: i64,
    ) -> Result<Option<Vec<ConvHead>>> {
        let pending: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND conv_id IS NULL)").bind(account_id).bind(folder_id).fetch_one(self.pool()).await?;
        if pending {
            return Ok(None);
        }
        type Head = (i64, Vec<u8>, DateTime<Utc>, String, i64);
        let rows: Vec<Head> =
            sqlx::query_as("SELECT id, conv_id, received_at, item_class, flags FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND conv_id IS NOT NULL")
                .bind(account_id)
                .bind(folder_id)
                .fetch_all(self.pool())
                .await?;
        Ok(Some(
            rows.into_iter()
                .filter_map(|(id, c, received_at, item_class, flags)| {
                    Some(ConvHead {
                        id,
                        conv: c.try_into().ok()?,
                        received_at,
                        item_class,
                        flags: Flags(flags),
                    })
                })
                .collect(),
        ))
    }

    /// The conversations that have a message of the folder with its latest delivery time, the messages being the mail
    /// items (`ipm.note*`, `ipm.schedule.meeting*`, `report.*`, no class) that match `view`. Grouped by the index, so a
    /// folder of 46,000 messages answers with its few thousand conversations. `None` when some item of the folder has no
    /// stored conversation yet.
    pub async fn folder_conversation_last(
        &self,
        account_id: i64,
        folder_id: i64,
        view: ConvView,
    ) -> Result<Option<Vec<([u8; 16], DateTime<Utc>)>>> {
        let pending: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND conv_id IS NULL)").bind(account_id).bind(folder_id).fetch_one(self.pool()).await?;
        if pending {
            return Ok(None);
        }
        let mode: i64 = match view {
            ConvView::All => 0,
            ConvView::Unread => 1,
            ConvView::Flagged => 2,
        };
        let rows: Vec<(Vec<u8>, String)> = sqlx::query_as(
            "SELECT conv_id, MAX(received_at) FROM item WHERE account_id = ?1 AND folder_id = ?2 AND (flags & 64) = 0 AND conv_id IS NOT NULL \
             AND (lower(item_class) LIKE 'ipm.note%' OR lower(item_class) LIKE 'ipm.schedule.meeting%' OR lower(item_class) LIKE 'report.%' OR item_class = '') \
             AND (?3 = 0 OR (?3 = 1 AND (flags & 1) = 0) OR (?3 = 2 AND (flags & 4) != 0)) GROUP BY conv_id",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(mode)
        .fetch_all(self.pool())
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for (c, t) in rows {
            let Ok(conv) = <[u8; 16]>::try_from(c) else {
                continue;
            };
            let at = DateTime::parse_from_rfc3339(&t.replacen(' ', "T", 1))
                .map_err(|e| crate::Error::Invalid(format!("received_at {t:?}: {e}")))?;
            out.push((conv, at.with_timezone(&Utc)));
        }
        Ok(Some(out))
    }

    /// [`Store::item_times`] for several items in one query (items that do not exist are left out).
    pub async fn item_times_many(
        &self,
        account_id: i64,
        ids: &[i64],
    ) -> Result<HashMap<i64, ItemTimes>> {
        let rows: Vec<(i64, i64, i64, DateTime<Utc>)> = sqlx::query_as("SELECT id, created_ms, modified_ms, received_at FROM item WHERE +account_id = ? AND id IN (SELECT value FROM json_each(?))")
            .bind(account_id)
            .bind(serde_json::to_string(ids)?)
            .fetch_all(self.pool())
            .await?;
        Ok(rows
            .into_iter()
            .map(|(id, c, m, r)| (id, ItemTimes::new(c, m, r)))
            .collect())
    }

    /// Items whose conversation is not stored yet.
    pub async fn conversations_pending(&self) -> Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE conv_id IS NULL")
                .fetch_one(self.pool())
                .await?,
        )
    }

    /// Stores the conversation of up to `limit` items that have none; returns how many it did. One short write
    /// transaction, so the protocols are only held up for the length of a batch.
    pub async fn backfill_conversations(&self, limit: i64) -> Result<usize> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id, subject FROM item WHERE conv_id IS NULL ORDER BY id LIMIT ?",
        )
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut tx = self.begin_write().await?;
        let mut n = 0;
        for (id, subject) in &rows {
            // A subject changed since the read leaves the row pending (the trigger already did).
            let done = sqlx::query(
                "UPDATE item SET conv_id = ? WHERE id = ? AND conv_id IS NULL AND subject = ?",
            )
            .bind(crate::conversation::id(subject).to_vec())
            .bind(id)
            .bind(subject)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            n += done as usize;
        }
        tx.commit().await?;
        Ok(n)
    }

    pub(crate) fn spawn_conversation_backfill(&self) {
        let store = self.clone();
        tokio::spawn(async move {
            let (mut done, mut started) = (0usize, None::<std::time::Instant>);
            loop {
                if store.pool().is_closed() {
                    return;
                }
                match store.backfill_conversations(BATCH).await {
                    Ok(0) => {
                        if done > 0 {
                            tracing::info!(
                                items = done,
                                seconds = started.map_or(0, |s| s.elapsed().as_secs()),
                                "conversation ids are stored for every item"
                            );
                        }
                        (done, started) = (0, None);
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                    Ok(n) => {
                        started.get_or_insert_with(std::time::Instant::now);
                        done += n;
                        // Leave the writer lock to the protocols between batches.
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "storing conversation ids failed; retrying");
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
            }
        });
    }
}
