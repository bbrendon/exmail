//! The event history: one row for each change a client can be told of, written in the transaction of the change.
//! EWS notifications are read from it.
//!
//! The store raises a `NotificationEvent` for every change and keeps it in the database's event table
//! (`Server.Storage.LogicalDataModel.EventHistory`), from which `EventSink`s read by event counter. Events older than
//! `EventHistoryRetentionPeriod` (7 days, `DatabaseSchema`) are removed (`EventHistory.CleanupEventHistory`).
//!
//! Folder-associated items, internal ("special") folders and the provisioning of a mailbox write no events.

use std::{cell::RefCell, collections::HashSet, future::Future};

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::{Error, Result, Store};

/// The kinds are the bits of Exchange's `EventType`.
pub const NEW_MAIL: i64 = 1;
pub const CREATED: i64 = 2;
pub const DELETED: i64 = 4;
pub const MODIFIED: i64 = 8;
pub const MOVED: i64 = 16;
pub const COPIED: i64 = 32;

/// How long an event is kept.
pub const RETENTION: chrono::TimeDelta = chrono::TimeDelta::days(7);

/// Rows one write transaction of [`Store::prune_events`] removes.
const PRUNE_BATCH: i64 = 2000;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Event {
    /// The event counter: rising over the whole database.
    pub seq: i64,
    pub at_ms: i64,
    pub kind: i64,
    pub is_folder: bool,
    pub object_id: i64,
    /// Of an item: its `created_modseq` at the time, the generation of the id it had.
    pub created_modseq: i64,
    pub parent_id: i64,
    /// Moved and copied: the object, its generation and its folder before.
    pub old_object_id: Option<i64>,
    pub old_created_modseq: Option<i64>,
    pub old_parent_id: Option<i64>,
    /// In an ordinary folder (of a move: the old or the new one), what a subscription to all folders sees.
    pub ipm: bool,
}

tokio::task_local! {
    /// The objects created, copied or moved in the running [`one_save`].
    static SAVE: RefCell<HashSet<(bool, i64)>>;
    /// The folder the folder being created is a copy of, and that folder's parent.
    static COPY_OF: (i64, i64);
}

/// Runs what one request does to an object as one save: an object it creates, copies or moves is not also reported
/// as modified by the further writes of the same request.
// The properties are set before the one `SaveChanges` that raises the object's event.
// Boxed before the async block: the callers' futures are large, and test threads have small stacks.
pub fn one_save<F: Future>(f: F) -> impl Future<Output = F::Output> {
    let f = Box::pin(f);
    async move {
        if SAVE.try_with(|_| ()).is_ok() {
            return f.await;
        }
        SAVE.scope(RefCell::default(), f).await
    }
}

/// A folder created inside is a copy of `source`, a child of `source_parent`.
pub fn copying<F: Future>(source: i64, source_parent: i64, f: F) -> impl Future<Output = F::Output> {
    COPY_OF.scope((source, source_parent), Box::pin(f))
}

/// Whether the event is to be written: not a modification of what the running [`one_save`] made.
fn wanted(kind: i64, is_folder: bool, id: i64) -> bool {
    SAVE.try_with(|s| {
        let mut made = s.borrow_mut();
        if kind == MODIFIED {
            return !made.contains(&(is_folder, id));
        }
        if matches!(kind, CREATED | COPIED | MOVED) {
            made.insert((is_folder, id));
        }
        true
    })
    .unwrap_or(true)
}

/// Where a moved or copied item was: id, `created_modseq` and folder.
pub(crate) type Old = (i64, i64, i64);

/// Writes an event of the item as it is now (a deletion: before the row goes).
pub(crate) async fn item_event(tx: &mut sqlx::SqliteConnection, kind: i64, item_id: i64, old: Option<Old>) -> Result<()> {
    if !wanted(kind, false, item_id) {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO event_history (account_id, at_ms, kind, is_folder, object_id, created_modseq, parent_id, old_object_id, \
         old_created_modseq, old_parent_id, ipm) \
         SELECT i.account_id, ?1, ?2, 0, i.id, i.created_modseq, i.folder_id, ?4, ?5, ?6, \
         EXISTS(SELECT 1 FROM folder f WHERE f.id IN (i.folder_id, CASE WHEN ?2 = 16 THEN ?6 END) AND f.hidden = 0 AND f.special IS NULL) \
         FROM item i WHERE i.id = ?3 AND (i.flags & 64) = 0",
    )
    .bind(Utc::now().timestamp_millis())
    .bind(kind)
    .bind(item_id)
    .bind(old.map(|o| o.0))
    .bind(old.map(|o| o.1))
    .bind(old.map(|o| o.2))
    .execute(tx)
    .await?;
    Ok(())
}

/// Writes the deletion of every message still in the folder, before the rows go.
pub(crate) async fn folder_items_deleted(tx: &mut sqlx::SqliteConnection, folder_id: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO event_history (account_id, at_ms, kind, is_folder, object_id, created_modseq, parent_id, ipm) \
         SELECT i.account_id, ?1, 4, 0, i.id, i.created_modseq, i.folder_id, f.hidden = 0 AND f.special IS NULL \
         FROM item i JOIN folder f ON f.id = i.folder_id WHERE i.folder_id = ?2 AND (i.flags & 64) = 0 ORDER BY i.uid",
    )
    .bind(Utc::now().timestamp_millis())
    .bind(folder_id)
    .execute(tx)
    .await?;
    Ok(())
}

/// Writes an event of the folder as it is now. `old`: the folder it was (moved: itself) and the parent that had it.
async fn write_folder(tx: &mut sqlx::SqliteConnection, kind: i64, folder_id: i64, old: Option<(i64, i64)>) -> Result<()> {
    if !wanted(kind, true, folder_id) {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO event_history (account_id, at_ms, kind, is_folder, object_id, created_modseq, parent_id, old_object_id, \
         old_created_modseq, old_parent_id, ipm) \
         SELECT d.account_id, ?1, ?2, 1, d.id, 0, COALESCE(d.parent_id, 0), ?4, 0, ?5, \
         EXISTS(SELECT 1 FROM folder p WHERE p.id IN (d.parent_id, CASE WHEN ?2 = 16 THEN ?5 END) AND p.hidden = 0 AND p.special IS NULL) \
         FROM folder d WHERE d.id = ?3 AND d.special IS NULL AND COALESCE(d.role, '') <> 'root'",
    )
    .bind(Utc::now().timestamp_millis())
    .bind(kind)
    .bind(folder_id)
    .bind(old.map(|o| o.0))
    .bind(old.map(|o| o.1))
    .execute(tx)
    .await?;
    Ok(())
}

/// A new folder: created, or copied inside [`copying`].
pub(crate) async fn folder_created(tx: &mut sqlx::SqliteConnection, folder_id: i64) -> Result<()> {
    match COPY_OF.try_with(|c| *c).ok() {
        Some(from) => write_folder(tx, COPIED, folder_id, Some(from)).await,
        None => write_folder(tx, CREATED, folder_id, None).await,
    }
}

pub(crate) async fn folder_moved(tx: &mut sqlx::SqliteConnection, folder_id: i64, old_parent: i64) -> Result<()> {
    write_folder(tx, MOVED, folder_id, Some((folder_id, old_parent))).await
}

pub(crate) async fn folder_modified(tx: &mut sqlx::SqliteConnection, folder_id: i64) -> Result<()> {
    write_folder(tx, MODIFIED, folder_id, None).await
}

pub(crate) async fn folder_deleted(tx: &mut sqlx::SqliteConnection, folder_id: i64) -> Result<()> {
    write_folder(tx, DELETED, folder_id, None).await
}

/// The event of a folder change that may hide or show the folder (`was_hidden`: before the change). Hiding one is told
/// as its deletion; changes of a folder that stays hidden are not told.
pub(crate) async fn folder_changed(tx: &mut sqlx::SqliteConnection, folder_id: i64, was_hidden: bool) -> Result<()> {
    let hidden: bool = sqlx::query_scalar("SELECT hidden FROM folder WHERE id = ?").bind(folder_id).fetch_one(&mut *tx).await?;
    match (was_hidden, hidden) {
        (false, true) => folder_deleted(tx, folder_id).await,
        (true, true) => Ok(()),
        _ => folder_modified(tx, folder_id).await,
    }
}

impl Store {
    /// The mailbox's events after the counter `seq`, oldest first, at most `limit`.
    pub async fn events_after(&self, account_id: i64, seq: i64, limit: u32) -> Result<Vec<Event>> {
        Ok(sqlx::query_as(
            "SELECT seq, at_ms, kind, is_folder, object_id, created_modseq, parent_id, old_object_id, old_created_modseq, \
             old_parent_id, ipm FROM event_history WHERE account_id = ? AND seq > ? ORDER BY seq LIMIT ?",
        )
        .bind(account_id)
        .bind(seq)
        .bind(limit)
        .fetch_all(self.pool())
        .await?)
    }

    /// The mailbox's events with a counter between `after` and `before` (both exclusive), newest first, at most
    /// `limit`: a bounded notification queue keeps the newest, so it is read from that end.
    pub async fn events_newest(&self, account_id: i64, after: i64, before: i64, limit: u32) -> Result<Vec<Event>> {
        Ok(sqlx::query_as(
            "SELECT seq, at_ms, kind, is_folder, object_id, created_modseq, parent_id, old_object_id, old_created_modseq, \
             old_parent_id, ipm FROM event_history WHERE account_id = ? AND seq > ? AND seq < ? ORDER BY seq DESC LIMIT ?",
        )
        .bind(account_id)
        .bind(after)
        .bind(before)
        .bind(limit)
        .fetch_all(self.pool())
        .await?)
    }

    /// The folders that were created, deleted, moved or copied after the counter `after`, oldest first, at most
    /// `limit`: the changes of the folder tree.
    pub async fn folder_tree_events_after(&self, account_id: i64, after: i64, limit: u32) -> Result<Vec<Event>> {
        Ok(sqlx::query_as(
            "SELECT seq, at_ms, kind, is_folder, object_id, created_modseq, parent_id, old_object_id, old_created_modseq, \
             old_parent_id, ipm FROM event_history WHERE account_id = ? AND seq > ? AND is_folder AND kind IN (?, ?, ?, ?) \
             ORDER BY seq LIMIT ?",
        )
        .bind(account_id)
        .bind(after)
        .bind(CREATED)
        .bind(DELETED)
        .bind(MOVED)
        .bind(COPIED)
        .bind(limit)
        .fetch_all(self.pool())
        .await?)
    }

    /// The counter of the newest event of the database (0 before the first).
    pub async fn last_event(&self) -> Result<i64> {
        Ok(sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name = 'event_history'")
            .fetch_optional(self.pool())
            .await?
            .unwrap_or(0))
    }

    /// Whether every event after the counter `seq` is still there.
    pub async fn events_kept_since(&self, seq: i64) -> Result<bool> {
        let first: i64 = sqlx::query_scalar(
            "SELECT COALESCE((SELECT MIN(seq) FROM event_history), \
             (SELECT seq + 1 FROM sqlite_sequence WHERE name = 'event_history'), 1)",
        )
        .fetch_one(self.pool())
        .await?;
        Ok(seq >= first - 1)
    }

    /// The identity of this database's event counter.
    pub async fn event_guid(&self) -> Result<Uuid> {
        let v: String = sqlx::query_scalar("SELECT value FROM dir_meta WHERE key = 'events.guid'").fetch_one(self.pool()).await?;
        Uuid::parse_str(&v).map_err(|_| Error::Invalid("events.guid is not a GUID".into()))
    }

    /// Removes the events older than the retention period, in batches. Returns how many.
    pub async fn prune_events(&self, now: DateTime<Utc>) -> Result<u64> {
        let cutoff = (now - RETENTION).timestamp_millis();
        let mut total = 0;
        loop {
            let n = sqlx::query("DELETE FROM event_history WHERE seq IN (SELECT seq FROM event_history WHERE at_ms < ? LIMIT ?)")
                .bind(cutoff)
                .bind(PRUNE_BATCH)
                .execute(self.writer())
                .await?
                .rows_affected();
            total += n;
            if n < PRUNE_BATCH as u64 {
                return Ok(total);
            }
        }
    }
}
