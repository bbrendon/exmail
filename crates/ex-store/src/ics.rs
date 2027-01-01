//! Storage support for MAPI incremental change synchronisation (ICS, MS-OXCFXICS).
//!
//! The change numbers themselves are the account `modseq` (see `mapi.rs`); this module adds what ICS needs on
//! top: consistent snapshots (rows plus the modseq they were read at), the identity (SourceKey, ChangeKey,
//! PredecessorChangeList) of objects a MAPI client imported, lookups by that identity, and the counter behind
//! `RopGetLocalReplicaIds`.

use crate::store::{Store, next_modseq};
use crate::{Error, Flags, Folder, Item, Result};

/// ICS bookkeeping of one message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IcsMeta {
    /// CN of the last content change.
    pub change_cn: i64,
    /// CN of the last read-state change (0 when it never changed).
    pub read_cn: i64,
    pub src_key: Option<Vec<u8>>,
    pub chg_key: Option<Vec<u8>>,
    pub pcl: Option<Vec<u8>>,
    /// The `change_cn` the imported identity belongs to; the identity is stale once `change_cn` moved on.
    pub ics_cn: i64,
    /// PidTagCreationTime / PidTagLastModificationTime in milliseconds since the Unix epoch (0: not recorded).
    pub created_ms: i64,
    pub modified_ms: i64,
    /// The account that created the message; `None` for
    /// delivered mail and for folders.
    pub creator: Option<i64>,
    /// Folders only: PidTagLocalCommitTimeMax in milliseconds (0: no top level object changed since it was recorded)
    /// and PidTagDeletedCountTotal.
    pub commit_ms: i64,
    pub deleted_total: i64,
}

impl IcsMeta {
    /// True when the stored ChangeKey and PCL still describe the current state of the object.
    pub fn identity_fresh(&self) -> bool {
        self.chg_key.is_some() && self.ics_cn == self.change_cn
    }
}

/// A message with its ICS bookkeeping.
#[derive(Debug, Clone)]
pub struct IcsItem {
    pub item: Item,
    pub meta: IcsMeta,
}

/// What a contents download plans with of one message: no content, only the change numbers, the identity of the
/// object and what the plan sorts and counts by.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct IcsLite {
    pub id: i64,
    pub uid: i64,
    #[sqlx(try_from = "i64")]
    pub flags: Flags,
    pub size: i64,
    pub received_at: chrono::DateTime<chrono::Utc>,
    pub change_cn: i64,
    pub read_cn: i64,
    pub src_key: Option<Vec<u8>>,
}

/// A consistent view of a folder for a contents download that reads only what the client does not have yet
/// (see [`Store::ics_snapshot`]).
#[derive(Debug, Clone)]
pub struct IcsSnapshot {
    /// The mailbox modseq the rows were read at.
    pub modseq: i64,
    /// Every message of the folder (FAI included).
    pub all_ids: Vec<i64>,
    /// The messages of the folder that carry an imported SourceKey: `(id, key)`.
    pub aliased: Vec<(i64, Vec<u8>)>,
    /// The messages with a modseq of `floor` or more, by uid.
    pub changed: Vec<IcsLite>,
}

/// A folder with its ICS identity. The folder's own `modseq` is its change number.
#[derive(Debug, Clone)]
pub struct IcsFolder {
    pub folder: Folder,
    pub meta: IcsMeta,
}

#[derive(sqlx::FromRow)]
struct ItemRow {
    #[sqlx(flatten)]
    item: Item,
    change_cn: i64,
    read_cn: i64,
    src_key: Option<Vec<u8>>,
    chg_key: Option<Vec<u8>>,
    pcl: Option<Vec<u8>>,
    ics_cn: i64,
    created_ms: i64,
    modified_ms: i64,
    creator: Option<i64>,
}

impl From<ItemRow> for IcsItem {
    fn from(r: ItemRow) -> Self {
        IcsItem {
            item: r.item,
            meta: IcsMeta {
                change_cn: r.change_cn,
                read_cn: r.read_cn,
                src_key: r.src_key,
                chg_key: r.chg_key,
                pcl: r.pcl,
                ics_cn: r.ics_cn,
                created_ms: r.created_ms,
                modified_ms: r.modified_ms,
                creator: r.creator,
                commit_ms: 0,
                deleted_total: 0,
            },
        }
    }
}

#[derive(sqlx::FromRow)]
struct FolderRow {
    #[sqlx(flatten)]
    folder: Folder,
    src_key: Option<Vec<u8>>,
    chg_key: Option<Vec<u8>>,
    pcl: Option<Vec<u8>>,
    ics_cn: i64,
    created_ms: i64,
    modified_ms: i64,
    commit_ms: i64,
    deleted_total: i64,
}

impl From<FolderRow> for IcsFolder {
    fn from(r: FolderRow) -> Self {
        let cn = r.folder.modseq;
        IcsFolder {
            folder: r.folder,
            meta: IcsMeta {
                change_cn: cn,
                read_cn: 0,
                src_key: r.src_key,
                chg_key: r.chg_key,
                pcl: r.pcl,
                ics_cn: r.ics_cn,
                created_ms: r.created_ms,
                modified_ms: r.modified_ms,
                creator: None,
                commit_ms: r.commit_ms,
                deleted_total: r.deleted_total,
            },
        }
    }
}

macro_rules! item_sql {
    () => {
        "SELECT id, account_id, folder_id, uid, item_class, subject, from_addr, to_addrs, message_id, sent_at, \
     received_at, size, flags, keywords, blob, props, modseq, created_modseq, conv_id, conv_index, change_cn, read_cn, src_key, chg_key, pcl, ics_cn, created_ms, modified_ms, creator FROM item"
    };
}
macro_rules! folder_sql {
    () => {
        "SELECT id, account_id, parent_id, display_name, folder_class, role, uid_validity, uid_next, modseq, deleted, hidden, special, \
     src_key, chg_key, pcl, ics_cn, created_ms, modified_ms, commit_ms, deleted_total FROM folder"
    };
}

/// When an item was created and last modified (PidTagCreationTime, PidTagLastModificationTime).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemTimes {
    pub created: chrono::DateTime<chrono::Utc>,
    pub modified: chrono::DateTime<chrono::Utc>,
}

impl ItemTimes {
    /// A value of 0 (not recorded) falls back to the delivery time, as MAPI does.
    pub(crate) fn new(
        created_ms: i64,
        modified_ms: i64,
        received: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        let at = |ms: i64| {
            if ms > 0 {
                chrono::DateTime::from_timestamp_millis(ms).unwrap_or(received)
            } else {
                received
            }
        };
        Self {
            created: at(created_ms),
            modified: at(modified_ms),
        }
    }
}

impl Store {
    /// The messages of a folder (`associated`: only FAI / only normal / both) together with the mailbox modseq
    /// they were read at, in one transaction. Everything with a change number above the returned modseq
    /// happens after the snapshot.
    pub async fn ics_items(
        &self,
        account_id: i64,
        folder_id: i64,
        associated: Option<bool>,
    ) -> Result<(i64, Vec<IcsItem>)> {
        let mut tx = self.pool().begin().await?;
        let modseq: i64 = sqlx::query_scalar("SELECT modseq FROM account WHERE id = ?")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
        let rows: Vec<ItemRow> = sqlx::query_as(concat!(
            item_sql!(),
            " WHERE account_id = ? AND folder_id = ? ORDER BY uid"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        crate::store::count_rows(rows.len());
        let items = rows
            .into_iter()
            .map(IcsItem::from)
            .filter(|i| associated.is_none_or(|a| i.item.flags.contains(Flags::ASSOCIATED) == a))
            .collect();
        Ok((modseq, items))
    }

    /// The folder's messages as a contents download needs them to plan: the ids of all of them, the imported
    /// SourceKeys, and the narrow rows of those with a modseq of `floor` or more (a message whose change numbers are
    /// both below `floor` cannot have changed after them: both are at most the message's modseq). The index
    /// `item_folder_modseq` serves the range, so a download that continues from a client's state reads only the
    /// messages that changed since. One transaction, with the mailbox modseq.
    pub async fn ics_snapshot(
        &self,
        account_id: i64,
        folder_id: i64,
        floor: i64,
    ) -> Result<IcsSnapshot> {
        let mut tx = self.pool().begin().await?;
        let modseq: i64 = sqlx::query_scalar("SELECT modseq FROM account WHERE id = ?")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
        // The folder is the account's (the item statements below then need no account column).
        let _owned: i64 =
            sqlx::query_scalar("SELECT id FROM folder WHERE id = ? AND account_id = ?")
                .bind(folder_id)
                .bind(account_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(Error::NotFound)?;
        let mut fallback = false;
        let mut rows: Vec<(IcsLite, Option<Vec<u8>>)> = Vec::new();
        let mut all_ids: Vec<i64> = Vec::new();
        let mut aliased: Vec<(i64, Vec<u8>)> = Vec::new();
        let mut changed: Vec<IcsLite> = Vec::new();
        if floor <= 1 {
            // An initial download sends every message, so every row is a candidate and one pass gives the ids, the
            // imported keys and the plan's rows. The rows are read as one JSON text: handing 46,000 rows over sqlx one
            // at a time costs about four times the fold. A text this reader does not understand falls back below.
            match ics_rows_json(&mut tx, folder_id, account_id, None).await? {
                Some(r) => rows = r,
                None => fallback = true,
            }
        } else {
            // The ids and the imported keys come from the indexes alone; only the messages at or above the floor are
            // read as plan rows.
            match ics_ids_json(&mut tx, folder_id).await? {
                Some(ids) => all_ids = ids,
                None => fallback = true,
            }
            match ics_keys_json(&mut tx, folder_id, account_id).await? {
                Some(keys) => {
                    aliased = keys
                        .into_iter()
                        .filter_map(|(id, k)| k.map(|k| (id, k)))
                        .collect()
                }
                None => fallback = true,
            }
            match ics_rows_json(&mut tx, folder_id, account_id, Some(floor)).await? {
                Some(r) => changed = r.into_iter().map(|r| r.0).collect(),
                None => fallback = true,
            }
        }
        if fallback {
            all_ids = sqlx::query_scalar("SELECT id FROM item WHERE folder_id = ?")
                .bind(folder_id)
                .fetch_all(&mut *tx)
                .await?;
            aliased = sqlx::query_as("SELECT id, src_key FROM item WHERE account_id = ?1 AND src_key IS NOT NULL AND folder_id = ?2").bind(account_id).bind(folder_id).fetch_all(&mut *tx).await?;
            changed = sqlx::query_as(
                "SELECT id, uid, flags, size, received_at, change_cn, read_cn, src_key FROM item WHERE folder_id = ?1 AND modseq >= ?2 AND account_id = ?3 ORDER BY uid",
            )
            .bind(folder_id)
            .bind(floor)
            .bind(account_id)
            .fetch_all(&mut *tx)
            .await?;
        } else if floor <= 1 {
            all_ids = rows.iter().map(|r| r.0.id).collect();
            aliased = rows
                .iter()
                .filter_map(|r| r.1.as_ref().map(|k| (r.0.id, k.clone())))
                .collect();
            changed = rows.into_iter().map(|r| r.0).collect();
        }
        tx.commit().await?;
        crate::store::count_rows(changed.len());
        Ok(IcsSnapshot {
            modseq,
            all_ids,
            aliased,
            changed,
        })
    }

    /// The messages of the folder with these ids, with their ICS bookkeeping, by id. A message that is gone from the
    /// folder is left out.
    pub async fn ics_items_by_ids(
        &self,
        account_id: i64,
        folder_id: i64,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, IcsItem>> {
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let rows: Vec<ItemRow> = sqlx::query_as(concat!(
            item_sql!(),
            // By the ids (primary key): `+folder_id` keeps the planner off the folder index (a scan of the whole folder per call).
            " WHERE +account_id = ? AND +folder_id = ? AND id IN (SELECT value FROM json_each(?))"
        ))
        .bind(account_id)
        .bind(folder_id)
        .bind(serde_json::to_string(ids)?)
        .fetch_all(self.pool())
        .await?;
        crate::store::count_rows(rows.len());
        Ok(rows
            .into_iter()
            .map(IcsItem::from)
            .map(|i| (i.item.id, i))
            .collect())
    }

    /// Every live folder (hidden and special ones included) with the mailbox modseq, in one transaction.
    pub async fn ics_folders(&self, account_id: i64) -> Result<(i64, Vec<IcsFolder>)> {
        let mut tx = self.pool().begin().await?;
        let modseq: i64 = sqlx::query_scalar("SELECT modseq FROM account WHERE id = ?")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
        let rows: Vec<FolderRow> = sqlx::query_as(concat!(
            folder_sql!(),
            " WHERE account_id = ? AND deleted = 0 ORDER BY id"
        ))
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((modseq, rows.into_iter().map(IcsFolder::from).collect()))
    }

    /// ICS bookkeeping of one message.
    pub async fn item_ics(&self, account_id: i64, item_id: i64) -> Result<IcsItem> {
        let r: ItemRow = sqlx::query_as(concat!(item_sql!(), " WHERE account_id = ? AND id = ?"))
            .bind(account_id)
            .bind(item_id)
            .fetch_optional(self.pool())
            .await?
            .ok_or(Error::NotFound)?;
        Ok(r.into())
    }

    /// The SourceKey a client imported for a folder, also of one that is deleted (notifications name it).
    pub async fn folder_source_key(&self, account_id: i64, folder_id: i64) -> Result<Option<Vec<u8>>> {
        Ok(sqlx::query_scalar::<_, Option<Vec<u8>>>("SELECT src_key FROM folder WHERE account_id = ? AND id = ?")
            .bind(account_id)
            .bind(folder_id)
            .fetch_optional(self.pool())
            .await?
            .flatten())
    }

    /// ICS identity of one folder.
    pub async fn folder_ics(&self, account_id: i64, folder_id: i64) -> Result<IcsFolder> {
        let r: FolderRow = sqlx::query_as(concat!(
            folder_sql!(),
            " WHERE account_id = ? AND id = ? AND deleted = 0"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_optional(self.pool())
        .await?
        .ok_or(Error::NotFound)?;
        Ok(r.into())
    }

    /// The message whose imported SourceKey is `key` (objects the server created have no stored key: their
    /// SourceKey is derived from the row id and resolved by the caller).
    pub async fn item_by_source_key(&self, account_id: i64, key: &[u8]) -> Result<Option<i64>> {
        Ok(
            sqlx::query_scalar("SELECT id FROM item WHERE account_id = ? AND src_key = ?")
                .bind(account_id)
                .bind(key)
                .fetch_optional(self.pool())
                .await?,
        )
    }

    /// Whether that message is in the folder `folder_id`: a key can name more than one (uploads of moved messages
    /// used to make a second one).
    pub async fn item_by_source_key_in(&self, account_id: i64, folder_id: i64, key: &[u8]) -> Result<Option<i64>> {
        Ok(
            sqlx::query_scalar("SELECT id FROM item WHERE account_id = ? AND src_key = ? AND folder_id = ?")
                .bind(account_id)
                .bind(key)
                .bind(folder_id)
                .fetch_optional(self.pool())
                .await?,
        )
    }

    /// The folder whose imported SourceKey is `key`.
    pub async fn folder_by_source_key(&self, account_id: i64, key: &[u8]) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM folder WHERE account_id = ? AND deleted = 0 AND src_key = ?",
        )
        .bind(account_id)
        .bind(key)
        .fetch_optional(self.pool())
        .await?)
    }

    /// Records the identity a client imported for a message (after the change that carried it was saved):
    /// they stay in force until the message changes again.
    pub async fn set_item_identity(
        &self,
        account_id: i64,
        item_id: i64,
        src_key: &[u8],
        chg_key: &[u8],
        pcl: &[u8],
    ) -> Result<()> {
        let n = sqlx::query("UPDATE item SET src_key = ?, chg_key = ?, pcl = ?, ics_cn = change_cn WHERE account_id = ? AND id = ?")
            .bind(src_key)
            .bind(chg_key)
            .bind(pcl)
            .bind(account_id)
            .bind(item_id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// A new change key and PredecessorChangeList for a message, in force until it changes again; its SourceKey,
    /// content and change numbers stay.
    pub async fn set_item_versions(&self, account_id: i64, item_id: i64, chg_key: &[u8], pcl: &[u8]) -> Result<()> {
        let n = sqlx::query("UPDATE item SET chg_key = ?, pcl = ?, ics_cn = change_cn WHERE account_id = ? AND id = ?")
            .bind(chg_key)
            .bind(pcl)
            .bind(account_id)
            .bind(item_id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Whether the message was deleted or moved out of the folder (the folder's MidsetDeleted).
    pub async fn deleted_from_folder(&self, account_id: i64, folder_id: i64, item_id: i64) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM tombstone t JOIN folder f ON f.id = t.folder_id \
             WHERE f.account_id = ? AND t.folder_id = ? AND t.item_id = ?)",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(item_id)
        .fetch_one(self.pool())
        .await?)
    }

    /// Records the identity a client imported for a folder (valid for the folder's current `modseq`).
    pub async fn set_folder_identity(
        &self,
        account_id: i64,
        folder_id: i64,
        src_key: &[u8],
        chg_key: &[u8],
        pcl: &[u8],
    ) -> Result<()> {
        let n = sqlx::query("UPDATE folder SET src_key = ?, chg_key = ?, pcl = ?, ics_cn = modseq WHERE account_id = ? AND id = ?")
            .bind(src_key)
            .bind(chg_key)
            .bind(pcl)
            .bind(account_id)
            .bind(folder_id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// The change key and PredecessorChangeList a client's upload leaves on an existing folder, which keeps its SourceKey
    /// and change number; like [`Store::set_folder_identity`] they stay in force until the folder changes again.
    pub async fn set_folder_versions(&self, account_id: i64, folder_id: i64, chg_key: &[u8], pcl: &[u8]) -> Result<()> {
        let n = sqlx::query("UPDATE folder SET chg_key = ?, pcl = ?, ics_cn = modseq WHERE account_id = ? AND id = ?")
            .bind(chg_key)
            .bind(pcl)
            .bind(account_id)
            .bind(folder_id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Records who created a message.
    pub async fn set_item_creator(
        &self,
        account_id: i64,
        item_id: i64,
        creator: i64,
    ) -> Result<()> {
        let n = sqlx::query("UPDATE item SET creator = ? WHERE account_id = ? AND id = ?")
            .bind(creator)
            .bind(account_id)
            .bind(item_id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// The account that created a message, if recorded.
    pub async fn item_creator(&self, account_id: i64, item_id: i64) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar::<_, Option<i64>>(
            "SELECT creator FROM item WHERE account_id = ? AND id = ?",
        )
        .bind(account_id)
        .bind(item_id)
        .fetch_optional(self.pool())
        .await?
        .flatten())
    }

    /// Creation and last modification time of every item of a folder, by item id. This is the one stored value
    /// PidTagLastModificationTime reads (`item.modified_ms`): protocol code that shows a "last modified" time of an
    /// item (EWS `LastModifiedTime`, OWA `LastModifiedTimeString`, ActiveSync Notes `LastModifiedDate`) takes it
    /// from here instead of `received_at`.
    pub async fn folder_item_times(
        &self,
        account_id: i64,
        folder_id: i64,
    ) -> Result<std::collections::HashMap<i64, ItemTimes>> {
        let rows: Vec<(i64, i64, i64, chrono::DateTime<chrono::Utc>)> =
            sqlx::query_as("SELECT id, created_ms, modified_ms, received_at FROM item WHERE account_id = ? AND folder_id = ?").bind(account_id).bind(folder_id).fetch_all(self.pool()).await?;
        Ok(rows
            .into_iter()
            .map(|(id, c, m, r)| (id, ItemTimes::new(c, m, r)))
            .collect())
    }

    /// [`Store::folder_item_times`] for one item.
    pub async fn item_times(&self, account_id: i64, item_id: i64) -> Result<ItemTimes> {
        let row: Option<(i64, i64, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
            "SELECT created_ms, modified_ms, received_at FROM item WHERE account_id = ? AND id = ?",
        )
        .bind(account_id)
        .bind(item_id)
        .fetch_optional(self.pool())
        .await?;
        row.map(|(c, m, r)| ItemTimes::new(c, m, r))
            .ok_or(Error::NotFound)
    }

    /// The recorded creators of the messages of a folder (messages without one are left out).
    pub async fn folder_item_creators(
        &self,
        account_id: i64,
        folder_id: i64,
    ) -> Result<std::collections::HashMap<i64, i64>> {
        let rows: Vec<(i64, i64)> = sqlx::query_as("SELECT id, creator FROM item WHERE account_id = ? AND folder_id = ? AND creator IS NOT NULL").bind(account_id).bind(folder_id).fetch_all(self.pool()).await?;
        Ok(rows.into_iter().collect())
    }

    /// Sets the creation and/or last modification time (milliseconds since the Unix epoch) of a message to what
    /// a client supplied. Exchange keeps the values a client sets on PidTagCreationTime and
    /// PidTagLastModificationTime; otherwise the creation time is the moment the message was created and the
    /// modification time the last content change.
    pub async fn set_item_times(
        &self,
        account_id: i64,
        item_id: i64,
        created_ms: Option<i64>,
        modified_ms: Option<i64>,
    ) -> Result<()> {
        let n = sqlx::query("UPDATE item SET created_ms = COALESCE(?, created_ms), modified_ms = COALESCE(?, modified_ms) WHERE account_id = ? AND id = ?")
            .bind(created_ms)
            .bind(modified_ms)
            .bind(account_id)
            .bind(item_id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Same for a folder.
    pub async fn set_folder_times(
        &self,
        account_id: i64,
        folder_id: i64,
        created_ms: Option<i64>,
        modified_ms: Option<i64>,
    ) -> Result<()> {
        let n = sqlx::query("UPDATE folder SET created_ms = COALESCE(?, created_ms), modified_ms = COALESCE(?, modified_ms) WHERE account_id = ? AND id = ?")
            .bind(created_ms)
            .bind(modified_ms)
            .bind(account_id)
            .bind(folder_id)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Reserves `count` consecutive counters for `RopGetLocalReplicaIds` and returns the first one. The
    /// counters come from the account's change number sequence (as in Exchange, where ids and change numbers
    /// share one replica counter), so they are persisted, never handed out twice, and a server-side change
    /// made later always has a higher number than an id a client allocated earlier.
    pub async fn allocate_replica_ids(&self, account_id: i64, count: u32) -> Result<u64> {
        let mut tx = self.begin_write().await?;
        let mut first = 0;
        for i in 0..count.max(1) {
            let n = next_modseq(&mut tx, account_id).await?;
            if i == 0 {
                first = n;
            }
        }
        tx.commit().await?;
        Ok(first as u64)
    }

    /// Allocates one change number without changing any row (a client import that ends up not modifying
    /// anything still consumes a number so its state stays monotonic).
    pub async fn allocate_change_number(&self, account_id: i64) -> Result<i64> {
        let mut tx = self.begin_write().await?;
        let n = next_modseq(&mut tx, account_id).await?;
        tx.commit().await?;
        Ok(n)
    }
}

/// A plan row as [`ics_rows_json`] folds it: delivery time and SourceKey still text.
type IcsLiteJson = (i64, i64, i64, i64, String, i64, i64, Option<String>);

fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    fn nibble(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    for p in b.chunks(2) {
        out.push(nibble(p[0])? << 4 | nibble(p[1])?);
    }
    Some(out)
}

/// The rows of one folded text, with their raw SourceKey; `None` if a value is not as the store writes it.
fn parse_ics_lite(text: &str) -> Option<Vec<(IcsLite, Option<Vec<u8>>)>> {
    let rows: Vec<IcsLiteJson> = serde_json::from_str(text).ok()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, uid, flags, size, received, change_cn, read_cn, src_key) in rows {
        let received_at = chrono::DateTime::parse_from_rfc3339(&received)
            .ok()?
            .with_timezone(&chrono::Utc);
        let src_key = match src_key {
            Some(h) => Some(hex_bytes(&h)?),
            None => None,
        };
        out.push((
            IcsLite {
                id,
                uid,
                flags: Flags(flags),
                size,
                received_at,
                change_cn,
                read_cn,
                src_key: src_key.clone(),
            },
            src_key,
        ));
    }
    Some(out)
}

/// The plan rows of a folder as one JSON text (the columns are the narrow [`IcsLite`] ones). `floor`: only messages
/// with a modseq at or above it; `None`: every message. `None` means the text was not one this reader understands.
async fn ics_rows_json(
    tx: &mut sqlx::SqliteConnection,
    folder_id: i64,
    account_id: i64,
    floor: Option<i64>,
) -> Result<Option<Vec<(IcsLite, Option<Vec<u8>>)>>> {
    let text: String = match floor {
        None => {
            sqlx::query_scalar(
                "SELECT COALESCE(json_group_array(json_array(id, uid, flags, size, received_at, change_cn, read_cn, CASE WHEN src_key IS NULL THEN NULL ELSE hex(src_key) END)), '[]') \
                 FROM (SELECT * FROM item WHERE folder_id = ? AND account_id = ? ORDER BY uid)",
            )
            .bind(folder_id)
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?
        }
        Some(floor) => {
            sqlx::query_scalar(
                "SELECT COALESCE(json_group_array(json_array(id, uid, flags, size, received_at, change_cn, read_cn, CASE WHEN src_key IS NULL THEN NULL ELSE hex(src_key) END)), '[]') \
                 FROM (SELECT * FROM item WHERE folder_id = ?1 AND modseq >= ?2 AND account_id = ?3 ORDER BY uid)",
            )
            .bind(folder_id)
            .bind(floor)
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?
        }
    };
    Ok(parse_ics_lite(&text))
}

/// The ids of every message of a folder, folded into one JSON text (the order is not the plan's; it sorts anyway).
async fn ics_ids_json(
    tx: &mut sqlx::SqliteConnection,
    folder_id: i64,
) -> Result<Option<Vec<i64>>> {
    let text: String = sqlx::query_scalar("SELECT COALESCE(json_group_array(id), '[]') FROM (SELECT id FROM item WHERE folder_id = ?)")
        .bind(folder_id)
        .fetch_one(&mut *tx)
        .await?;
    Ok(serde_json::from_str(&text).ok())
}

/// The imported SourceKeys of a folder, folded into one JSON text with their ids. An empty list means no message
/// carries one (the common case); `None` means the text was not one this reader understands.
async fn ics_keys_json(
    tx: &mut sqlx::SqliteConnection,
    folder_id: i64,
    account_id: i64,
) -> Result<Option<Vec<(i64, Option<Vec<u8>>)>>> {
    let text: String = sqlx::query_scalar(
        "SELECT COALESCE(json_group_array(json_array(id, hex(src_key))), '[]') \
         FROM (SELECT id, src_key FROM item WHERE account_id = ? AND src_key IS NOT NULL AND folder_id = ?)",
    )
    .bind(account_id)
    .bind(folder_id)
    .fetch_one(&mut *tx)
    .await?;
    let Some(rows): Option<Vec<(i64, Option<String>)>> = serde_json::from_str(&text).ok() else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(rows.len());
    for (id, key) in rows {
        match key {
            Some(h) => match hex_bytes(&h) {
                Some(k) => out.push((id, Some(k))),
                None => return Ok(None),
            },
            None => out.push((id, None)),
        }
    }
    Ok(Some(out))
}
