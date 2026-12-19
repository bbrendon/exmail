//! What a message list sorts and filters on (the web mail client's Filter and Sort menus).
//!
//! The item index has the columns a list in delivery order needs. Sorting by sender, recipient or importance and the
//! filters "has files", "to me" and "mentions me" need values that are only in the message itself. They are kept in a
//! side table (`item_list`, migration 0041), derived from the start of the message by the layer that shows the list, so
//! a list sorts on exactly what its rows show. Exchange keeps them as message properties (`PidTagImportance`,
//! `PidTagMessageToMe`, `PidTagMessageCcMe`, `ItemSchema.Mentions`, ...) and its views sort on those.
//!
//! An item without a current row is *pending*: [`Store::list_pending`] / [`Store::list_pending_after`] name them and
//! [`Store::put_list_facts`] stores what the layer read. A row goes away with the content it was read from (triggers).

use crate::error::Result;
use crate::msgsize::size_sql;
use crate::store::Store;
use chrono::{DateTime, Utc};

/// Version of the derived values: rows of another version are pending again.
const VERSION: i64 = 1;

/// The values of a message that only its content has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListFacts {
    /// The sender's display name, else the address.
    pub from_name: String,
    /// The To recipients' names (else addresses), `; ` between them (`PidTagDisplayTo`).
    pub to_names: String,
    /// `PidTagImportance`: 0 low, 1 normal, 2 high.
    pub importance: i64,
    pub has_attachments: bool,
    /// To and Cc addresses, lowercased, one per line.
    pub recipients: String,
    /// Mentioned addresses (`ItemSchema.Mentions`), lowercased, one per line.
    pub mentions: String,
    /// `ItemSchema.AtAllMention`.
    pub at_all: bool,
}

impl Default for ListFacts {
    /// Of a message without any of it: normal importance, the rest empty.
    fn default() -> Self {
        Self {
            from_name: String::new(),
            to_names: String::new(),
            importance: 1,
            has_attachments: false,
            recipients: String::new(),
            mentions: String::new(),
            at_all: false,
        }
    }
}

/// What to read of every message of a folder; a column that is not asked for comes back empty.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListQuery {
    /// Focused (`Some(false)`) or Other (`Some(true)`) messages only.
    pub other: Option<bool>,
    pub unread: bool,
    pub flagged: bool,
    /// Return the subjects (otherwise only those that name a conversation not stored yet).
    pub subject: bool,
    pub size: bool,
}

/// One message of a folder as far as sorting and filtering need it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ListRow {
    pub id: i64,
    pub received_at: DateTime<Utc>,
    pub conv_id: Option<Vec<u8>>,
    pub item_class: String,
    /// Set when asked for, and always for a message whose conversation is not stored yet (its subject names it).
    pub subject: String,
    pub from_addr: String,
    pub to_addrs: String,
    pub size: i64,
    pub flags: i64,
    /// JSON array (categories and protocol keywords).
    pub keywords: String,
    /// The message has content, so its facts can be read.
    pub has_content: bool,
    /// The facts below are there.
    pub known: bool,
    pub from_name: String,
    pub to_names: String,
    pub importance: i64,
    pub has_attachments: bool,
    pub recipients: String,
    pub mentions: String,
    pub at_all: bool,
}

impl Store {
    /// The store was closed (a background task of another layer ends then).
    pub fn is_closed(&self) -> bool {
        self.pool().is_closed()
    }

    /// The listed (not associated) messages of a folder that `q` asks for, in no particular order. `keep`: ids that are
    /// returned even when `unread` / `flagged` leaves them out.
    pub async fn list_rows(&self, account_id: i64, folder_id: i64, q: ListQuery, keep: &[i64]) -> Result<Vec<ListRow>> {
        Ok(sqlx::query_as(concat!(
            "SELECT i.id, i.received_at, i.conv_id, i.item_class, \
             CASE WHEN ?6 OR i.conv_id IS NULL THEN i.subject ELSE '' END AS subject, i.from_addr, i.to_addrs, \
             CASE WHEN ?7 THEN (",
            size_sql!(),
            ") ELSE 0 END AS size, i.flags, i.keywords, i.blob IS NOT NULL AS has_content, l.item_id IS NOT NULL AS known, \
             COALESCE(l.from_name, '') AS from_name, COALESCE(l.to_names, '') AS to_names, COALESCE(l.importance, 1) AS importance, \
             COALESCE(l.has_attachments, 0) AS has_attachments, COALESCE(l.recipients, '') AS recipients, \
             COALESCE(l.mentions, '') AS mentions, COALESCE(l.at_all, 0) AS at_all \
             FROM item i LEFT JOIN item_list l ON l.item_id = i.id AND l.v = ?9 \
             WHERE i.account_id = ?1 AND i.folder_id = ?2 AND (i.flags & 64) = 0 \
             AND (?3 IS NULL OR (COALESCE(json_extract(i.props, '$.InferenceClassification'), 0) = 1) = ?3) \
             AND (((NOT ?4 OR (i.flags & 1) = 0) AND (NOT ?5 OR (i.flags & 4) != 0)) OR i.id IN (SELECT value FROM json_each(?8)))"
        ))
        .bind(account_id)
        .bind(folder_id)
        .bind(q.other)
        .bind(q.unread)
        .bind(q.flagged)
        .bind(q.subject)
        .bind(q.size)
        .bind(serde_json::to_string(keep)?)
        .bind(VERSION)
        .fetch_all(self.pool())
        .await?)
    }

    /// Up to `limit` messages of a folder whose facts are pending, newest first: the id and the content's hash.
    pub async fn list_pending(&self, account_id: i64, folder_id: i64, limit: i64) -> Result<Vec<(i64, String)>> {
        Ok(sqlx::query_as(
            "SELECT i.id, i.blob FROM item i WHERE i.account_id = ?1 AND i.folder_id = ?2 AND (i.flags & 64) = 0 AND i.blob IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM item_list l WHERE l.item_id = i.id AND l.v = ?3) ORDER BY i.received_at DESC, i.id DESC LIMIT ?4",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(VERSION)
        .bind(limit.max(0))
        .fetch_all(self.pool())
        .await?)
    }

    /// Up to `limit` messages of the whole store whose facts are pending, with an id above `after`, by id (the
    /// background task).
    pub async fn list_pending_after(&self, after: i64, limit: i64) -> Result<Vec<(i64, String)>> {
        Ok(sqlx::query_as(
            "SELECT i.id, i.blob FROM item i WHERE i.id > ?1 AND (i.flags & 64) = 0 AND i.blob IS NOT NULL \
             AND NOT EXISTS (SELECT 1 FROM item_list l WHERE l.item_id = i.id AND l.v = ?2) ORDER BY i.id LIMIT ?3",
        )
        .bind(after)
        .bind(VERSION)
        .bind(limit.max(0))
        .fetch_all(self.pool())
        .await?)
    }

    /// Stores the facts read from messages (`(id, content hash, facts)`); one whose content changed meanwhile, or that is
    /// gone, stays pending.
    pub async fn put_list_facts(&self, rows: &[(i64, String, ListFacts)]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin_write().await?;
        for (id, blob, f) in rows {
            sqlx::query(
                "INSERT OR REPLACE INTO item_list (item_id, v, from_name, to_names, importance, has_attachments, recipients, mentions, at_all) \
                 SELECT id, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10 FROM item WHERE id = ?1 AND blob = ?2",
            )
            .bind(id)
            .bind(blob)
            .bind(VERSION)
            .bind(&f.from_name)
            .bind(&f.to_names)
            .bind(f.importance)
            .bind(f.has_attachments)
            .bind(&f.recipients)
            .bind(&f.mentions)
            .bind(f.at_all)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
