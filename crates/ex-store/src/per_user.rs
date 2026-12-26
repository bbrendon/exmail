//! Foreign per-user read state of a private mailbox.

use crate::error::Result;
use crate::store::Store;

/// One foreign per-user entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PerUserForeign {
    /// The folder's long term id without padding: GUID (wire order) and 6 byte GLOBCNT, 22 bytes.
    pub folder_ltid: Vec<u8>,
    /// The replica GUID the entry belongs to (16 bytes, wire order).
    pub replica_guid: Vec<u8>,
}

impl Store {
    /// Stores (or replaces) the entry of a folder.
    pub async fn per_user_foreign_put(
        &self,
        account_id: i64,
        folder_ltid: &[u8],
        replica_guid: &[u8],
        idset: &[u8],
    ) -> Result<()> {
        sqlx::query("INSERT OR REPLACE INTO per_user_foreign (account_id, folder_ltid, replica_guid, idset) VALUES (?, ?, ?, ?)")
            .bind(account_id)
            .bind(folder_ltid)
            .bind(replica_guid)
            .bind(idset)
            .execute(self.writer())
            .await?;
        Ok(())
    }

    /// The entry of a folder: its replica GUID and IDSET.
    pub async fn per_user_foreign(
        &self,
        account_id: i64,
        folder_ltid: &[u8],
    ) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
        Ok(sqlx::query_as("SELECT replica_guid, idset FROM per_user_foreign WHERE account_id = ? AND folder_ltid = ?")
            .bind(account_id)
            .bind(folder_ltid)
            .fetch_optional(self.pool())
            .await?)
    }

    /// The entries whose folder id is at or after `start` (binary order), at most `limit`.
    pub async fn per_user_foreign_from(
        &self,
        account_id: i64,
        start: &[u8],
        limit: i64,
    ) -> Result<Vec<PerUserForeign>> {
        let rows: Vec<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
            "SELECT folder_ltid, replica_guid FROM per_user_foreign WHERE account_id = ? AND folder_ltid >= ? ORDER BY folder_ltid LIMIT ?",
        )
        .bind(account_id)
        .bind(start)
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(folder_ltid, replica_guid)| PerUserForeign {
                folder_ltid,
                replica_guid,
            })
            .collect())
    }

    /// The entries of one replica GUID, in folder id order, at most `limit`.
    pub async fn per_user_foreign_of_replica(
        &self,
        account_id: i64,
        replica_guid: &[u8],
        limit: i64,
    ) -> Result<Vec<Vec<u8>>> {
        let rows: Vec<(Vec<u8>,)> =
            sqlx::query_as("SELECT folder_ltid FROM per_user_foreign WHERE account_id = ? AND replica_guid = ? ORDER BY folder_ltid LIMIT ?")
                .bind(account_id)
                .bind(replica_guid)
                .bind(limit)
                .fetch_all(self.pool())
                .await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }
}
