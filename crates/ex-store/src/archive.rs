//! In-Place Archive: a second mailbox of a user (own GUID, own folder tree) in the same database.
//!
//! The archive is an `account` row of kind `archive`, hidden from every directory listing, linked by `archive_link`.
//! Its folder tree is provisioned like an archive session's default folders (`SessionCapabilities.ArchiveSessionCapabilities`
//! has `MustHideDefaultFolders`, so `DefaultFolderHelper.ShouldMoveToNonIpmSubtree` puts the hideable default folders under the
//! root): only Deleted Items (and Files / ExternalContacts) are below "Top of Information Store"; lab EWS FindFolder.

use crate::error::{Error, Result};
use crate::model::{Account, FolderRole};
use chrono::Utc;
use uuid::Uuid;

/// The archive name(s) of a mailbox, one per line (`msExchArchiveName`).
pub const ARCHIVE_NAME_ATTR: &str = "archive_name";
/// `ArchiveQuota` / `ArchiveWarningQuota`, a [`crate::quota::Limit`] attribute value; absent: 100 GB / 90 GB.
pub const ARCHIVE_QUOTA_ATTR: &str = "archive_quota";
pub const ARCHIVE_WARNING_QUOTA_ATTR: &str = "archive_warning_quota";

/// `ADRecipient.StampMailboxDefaultValues`: `DefaultArchiveQuota` 100 GB, `DefaultArchiveWarningQuota` 90 GB.
pub const DEFAULT_ARCHIVE_QUOTA: u64 = 100 * 1024 * 1024 * 1024;
pub const DEFAULT_ARCHIVE_WARNING_QUOTA: u64 = 90 * 1024 * 1024 * 1024;

/// Attribute of the owner set by the first archive logon (`ArchiveStatus` Active).
pub const ARCHIVE_ACTIVE_ATTR: &str = "archive_active";

/// Longest `ArchiveName` value (`UIImpactStringLengthConstraint` 0..512).
pub const MAX_ARCHIVE_NAME: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveLink {
    pub primary_id: i64,
    pub archive_id: i64,
    pub guid: Uuid,
    /// False after `Disable-Mailbox -Archive`: the link keeps the GUID so that a later enable reconnects the data.
    pub active: bool,
}

type LinkRow = (i64, i64, String, bool);

fn link_of(r: LinkRow) -> Result<ArchiveLink> {
    Ok(ArchiveLink {
        primary_id: r.0,
        archive_id: r.1,
        guid: Uuid::parse_str(&r.2).map_err(|_| Error::Invalid("archive guid".into()))?,
        active: r.3,
    })
}

impl crate::Store {
    /// The archive link of a mailbox, active or not.
    pub async fn archive_link(&self, primary_id: i64) -> Result<Option<ArchiveLink>> {
        let r: Option<LinkRow> = sqlx::query_as("SELECT primary_id, archive_id, guid, active FROM archive_link WHERE primary_id = ?")
            .bind(primary_id)
            .fetch_optional(self.pool())
            .await?;
        r.map(link_of).transpose()
    }

    /// The active archive of a mailbox.
    pub async fn archive_of(&self, primary_id: i64) -> Result<Option<ArchiveLink>> {
        Ok(self.archive_link(primary_id).await?.filter(|l| l.active))
    }

    /// The active archive GUID of every mailbox that has one (one query, for directory listings).
    pub async fn active_archive_guids(&self) -> Result<std::collections::HashMap<i64, Uuid>> {
        let rows: Vec<(i64, String)> = sqlx::query_as("SELECT primary_id, guid FROM archive_link WHERE active = 1")
            .fetch_all(self.pool())
            .await?;
        Ok(rows.into_iter().filter_map(|(id, g)| Some((id, Uuid::parse_str(&g).ok()?))).collect())
    }

    /// The active archive with this GUID.
    pub async fn archive_by_guid(&self, guid: Uuid) -> Result<Option<ArchiveLink>> {
        let r: Option<LinkRow> = sqlx::query_as("SELECT primary_id, archive_id, guid, active FROM archive_link WHERE guid = ? AND active = 1")
            .bind(guid.to_string())
            .fetch_optional(self.pool())
            .await?;
        r.map(link_of).transpose()
    }

    /// The archive that owns this archive account, when `account_id` is one.
    pub async fn archive_owner(&self, archive_account_id: i64) -> Result<Option<ArchiveLink>> {
        let r: Option<LinkRow> = sqlx::query_as("SELECT primary_id, archive_id, guid, active FROM archive_link WHERE archive_id = ?")
            .bind(archive_account_id)
            .fetch_optional(self.pool())
            .await?;
        r.map(link_of).transpose()
    }

    /// Creates the archive of a mailbox. `guid`: `-ArchiveGuid`; without it a disabled archive of the mailbox is reconnected
    /// (`IsArchiveRecoverable`), else a new GUID is made. `name` is the archive display name (`ArchiveName[0]`).
    /// [`Error::Conflict`] when the mailbox already has an archive (`ErrorArchiveAlreadyPresent`).
    pub async fn enable_archive(&self, primary_id: i64, guid: Option<Uuid>, name: &str) -> Result<ArchiveLink> {
        let primary = self.account(primary_id).await?;
        if let Some(l) = self.archive_link(primary_id).await? {
            if l.active {
                return Err(Error::Conflict("archive".into()));
            }
            // Disabled by an older build.
            self.disconnect_archive(l.archive_id).await?;
        }
        if let Some(g) = guid
            && (self.archive_by_guid(g).await?.is_some()
                || self.account_by_address(&ex_core::ids::archive_address(g)).await?.is_some()
                || ex_core::ids::mailbox_guid(&primary.primary_address) == g)
        {
            return Err(Error::Conflict("archive guid".into()));
        }
        // The disabled archive comes back, if it is still kept and no other GUID was asked for.
        if let Some((id, guid)) = self.recoverable_archive(primary_id, guid).await? {
            self.connect_archive(id, primary_id, guid).await?;
            self.set_display_name(id, name).await?;
            return Ok(ArchiveLink { primary_id, archive_id: id, guid, active: true });
        }
        let guid = guid.unwrap_or_else(Uuid::new_v4);
        let acct = self
            .create_account_of_kind(&ex_core::ids::archive_address(guid), name, None, "archive")
            .await?;
        self.provision_archive_tree(acct.id).await?;
        sqlx::query("INSERT INTO archive_link (primary_id, archive_id, guid, active, created_at) VALUES (?, ?, ?, 1, ?)")
            .bind(primary_id)
            .bind(acct.id)
            .bind(guid.to_string())
            .bind(Utc::now())
            .execute(self.writer())
            .await?;
        self.dir_touched().await;
        Ok(ArchiveLink { primary_id, archive_id: acct.id, guid, active: true })
    }

    /// `Disable-Mailbox -Archive`: the archive mailbox is disconnected. It is kept, under its GUID, until
    /// `MailboxRetention` has passed. `false` when there was none.
    pub async fn disable_archive(&self, primary_id: i64) -> Result<bool> {
        let Some(l) = self.archive_link(primary_id).await? else { return Ok(false) };
        self.disconnect_archive(l.archive_id).await?;
        Ok(true)
    }

    /// Removes an archive account with all its data.
    pub(crate) async fn delete_archive_account(&self, archive_id: i64) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("INSERT OR REPLACE INTO blob_orphan (hash, at) SELECT DISTINCT blob, ? FROM item WHERE account_id = ? AND blob IS NOT NULL")
            .bind(Utc::now().timestamp())
            .bind(archive_id)
            .execute(&mut *tx)
            .await?;
        crate::store::retire_account_id(&mut tx, archive_id).await?;
        sqlx::query("DELETE FROM account_all WHERE id = ? AND kind = 'archive'").bind(archive_id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The default folders of an archive: all hideable ones directly under the root, Deleted Items below the IPM root.
    async fn provision_archive_tree(&self, archive_id: i64) -> Result<()> {
        let root = self.folder_by_role(archive_id, FolderRole::Root).await?;
        let ipm = self.folder_by_role(archive_id, FolderRole::MsgFolderRoot).await?;
        sqlx::query(
            "UPDATE folder SET parent_id = ? WHERE account_id = ? AND parent_id = ? AND role IS NOT NULL AND role <> 'deleteditems'",
        )
        .bind(root.id)
        .bind(archive_id)
        .bind(ipm.id)
        .execute(self.writer())
        .await?;
        Ok(())
    }

    /// Copies an item into a folder of another mailbox of the same user (`FolderArchiver` / `LocalArchiveProcessor.MoveToArchive`:
    /// `CopyItems` into the archive session). The copy is a new item with the same content and properties.
    pub async fn copy_item_across(&self, from_account: i64, item_id: i64, to_account: i64, dest_folder: i64) -> Result<i64> {
        self.item(from_account, item_id).await?;
        self.folder(to_account, dest_folder).await?;
        let mut tx = self.begin_write().await?;
        let modseq = crate::store::next_modseq(&mut tx, to_account).await?;
        let uid = crate::store::take_uid(&mut tx, dest_folder).await?;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO item (account_id, folder_id, uid, item_class, subject, from_addr, to_addrs, message_id, \
             sent_at, received_at, size, flags, keywords, blob, props, modseq, created_modseq, conv_id, conv_index, msg_size) \
             SELECT ?5, ?1, ?2, item_class, subject, from_addr, to_addrs, message_id, sent_at, received_at, \
             size, flags, keywords, blob, props, ?3, ?3, conv_id, conv_index, msg_size FROM item WHERE id = ?4 AND account_id = ?6 RETURNING id",
        )
        .bind(dest_folder)
        .bind(uid)
        .bind(modseq)
        .bind(item_id)
        .bind(to_account)
        .bind(from_account)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO item_prop (item_id, tag, value) SELECT ?, tag, value FROM item_prop WHERE item_id = ?")
            .bind(id)
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        crate::events::item_event(&mut tx, crate::events::CREATED, id, None).await?;
        tx.commit().await?;
        self.notify(to_account, Some(dest_folder), modseq);
        Ok(id)
    }

    /// Marks the archive as used (`ArchiveStatus` Active, set by the first logon).
    pub async fn archive_mark_active(&self, primary_id: i64) -> Result<()> {
        let n = sqlx::query("INSERT INTO account_attr (account_id, name, value, source) VALUES (?, ?, 'true', 'local') ON CONFLICT DO NOTHING")
            .bind(primary_id)
            .bind(ARCHIVE_ACTIVE_ATTR)
            .execute(self.writer())
            .await?
            .rows_affected();
        if n > 0 {
            self.dir_touched().await;
        }
        Ok(())
    }

    /// The archive's display name, quotas and status as the directory shows them.
    pub async fn archive_account(&self, primary_id: i64) -> Result<Option<Account>> {
        match self.archive_of(primary_id).await? {
            Some(l) => Ok(Some(self.account(l.archive_id).await?)),
            None => Ok(None),
        }
    }
}
