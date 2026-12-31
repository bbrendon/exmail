//! The limits of a public folder: the values an administrator set (table `public_folder_limit`; the same values are
//! the folder properties clients read), and where they are enforced. A folder without own values has no limit (exmail has no organization-wide public folder limits).

use crate::mapi::{Table, set_overlay_tx};
use crate::store::next_modseq;
use crate::{Error, PropBlob, QuotaKind, Result, Store};

/// `PidTagOverallAgeLimit`, seconds.
pub const AGE_LIMIT: u32 = 0x6699_0003;
/// `PidTagRetentionAgeLimit`, seconds.
pub const RETENTION: u32 = 0x66C4_0003;
/// `PidTagDisablePeruserRead`.
pub const DISABLE_PER_USER_READ: u32 = 0x66C5_000B;
/// `PidTagPfOverHardQuotaLimit` (`ProhibitPostQuota`), KB, -1 unlimited.
pub const PROHIBIT_POST: u32 = 0x6721_0003;
/// `PidTagPfMsgSizeLimit` (`MaxItemSize`), KB, -1 unlimited.
pub const MAX_ITEM: u32 = 0x6722_0003;
/// `PidTagQuotaStorageWarning` (`IssueWarningQuota`), KB, -1 unlimited.
pub const ISSUE_WARNING: u32 = 0x677B_0003;

/// The properties a new public folder takes from its parent.
// The age limit is not copied.
pub(crate) const INHERITED: [u32; 5] = [ISSUE_WARNING, PROHIBIT_POST, MAX_ITEM, RETENTION, DISABLE_PER_USER_READ];

/// The own values of a public folder; `None` is "not set".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PfLimits {
    pub issue_warning_kb: Option<i32>,
    pub prohibit_post_kb: Option<i32>,
    pub max_item_kb: Option<i32>,
    pub age_limit_secs: Option<i32>,
    pub retention_secs: Option<i32>,
    pub per_user_read_disabled: bool,
}

/// A size in KB as bytes; unset and unlimited (-1) are no limit.
fn bytes_of(kb: Option<i32>) -> Option<u64> {
    kb.filter(|k| *k >= 0).map(|k| k as u64 * 1024)
}

/// Is a message of `size` bytes refused by the folder's `MaxItemSize`? A small excess (up to 1 MB, or under a tenth of
/// the limit) is accepted.
fn item_too_large(size: u64, max: u64) -> bool {
    let excess = size.saturating_sub(max);
    excess > 1_048_576 && excess >= max / 10
}

/// Calendar items have their own size limit (`MaxCalendaringMessageSize`), not the folder's.
fn calendar_class(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.starts_with("ipm.appointment") || c.starts_with("ipm.schedule")
}

impl Store {
    /// The limits of folder `folder_id` (nothing set for a folder that is not a public folder).
    pub async fn pf_limits(&self, folder_id: i64) -> Result<PfLimits> {
        let rows: Vec<(i64, i32)> = sqlx::query_as("SELECT tag, value FROM public_folder_limit WHERE folder_id = ?")
            .bind(folder_id)
            .fetch_all(self.pool())
            .await?;
        let mut l = PfLimits::default();
        for (tag, value) in rows {
            match tag as u32 {
                ISSUE_WARNING => l.issue_warning_kb = Some(value),
                PROHIBIT_POST => l.prohibit_post_kb = Some(value),
                MAX_ITEM => l.max_item_kb = Some(value),
                AGE_LIMIT => l.age_limit_secs = Some(value),
                RETENTION => l.retention_secs = Some(value),
                DISABLE_PER_USER_READ => l.per_user_read_disabled = value != 0,
                _ => {}
            }
        }
        Ok(l)
    }

    /// An administrator's write (Set-PublicFolder): sets the limits in `set` and removes those in `delete`, both the
    /// enforced value and the folder property clients read, in one transaction.
    pub async fn set_pf_limits(&self, folder_id: i64, set: &[(u32, i32)], delete: &[u32]) -> Result<()> {
        let account = self.public_account().await?.id;
        self.folder(account, folder_id).await?;
        let blobs: Vec<PropBlob> = set
            .iter()
            .map(|&(tag, v)| PropBlob {
                tag,
                value: if tag == DISABLE_PER_USER_READ { vec![u8::from(v != 0)] } else { v.to_le_bytes().to_vec() },
            })
            .collect();
        let ids: Vec<u16> = delete.iter().map(|t| (t >> 16) as u16).collect();
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account).await?;
        set_overlay_tx(&mut tx, Table::Folder, folder_id, &blobs, &ids).await?;
        for &(tag, value) in set {
            sqlx::query("INSERT OR REPLACE INTO public_folder_limit (folder_id, tag, value) VALUES (?, ?, ?)")
                .bind(folder_id)
                .bind(i64::from(tag))
                .bind(value)
                .execute(&mut *tx)
                .await?;
        }
        for &tag in delete {
            sqlx::query("DELETE FROM public_folder_limit WHERE folder_id = ? AND tag = ?")
                .bind(folder_id)
                .bind(i64::from(tag))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("UPDATE folder SET modseq = ? WHERE id = ?").bind(modseq).bind(folder_id).execute(&mut *tx).await?;
        crate::events::folder_modified(&mut tx, folder_id).await?;
        tx.commit().await?;
        self.emit(account, None, modseq);
        Ok(())
    }

    /// A new public folder takes its parent's quotas, size limit, retention and per-user read setting.
    pub async fn inherit_pf_limits(&self, parent_id: i64, folder_id: i64) -> Result<()> {
        let rows: Vec<(i64, i32)> = sqlx::query_as("SELECT tag, value FROM public_folder_limit WHERE folder_id = ?")
            .bind(parent_id)
            .fetch_all(self.pool())
            .await?;
        let set: Vec<(u32, i32)> =
            rows.into_iter().map(|(t, v)| (t as u32, v)).filter(|(t, _)| INHERITED.contains(t)).collect();
        if set.is_empty() {
            return Ok(());
        }
        self.set_pf_limits(folder_id, &set, &[]).await
    }

    /// The folder property ids a client may not set or delete on the folders of `account_id`: the limits, on public
    /// folders.
    pub async fn client_refused_folder_props(&self, account_id: i64) -> Result<&'static [u16]> {
        const IDS: [u16; 6] = [0x6699, 0x66C4, 0x66C5, 0x6721, 0x6722, 0x677B];
        Ok(if self.public_account_id().await? == Some(account_id) { &IDS } else { &[] })
    }

    /// Refuses a new message of a public folder that is already over its `ProhibitPostQuota`, or one larger than the
    /// folder's `MaxItemSize`.
    pub(crate) async fn check_public_save(&self, folder_id: i64, class: &str, size: u64) -> Result<()> {
        let l = self.pf_limits(folder_id).await?;
        if let Some(limit) = bytes_of(l.prohibit_post_kb) {
            let used: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(size), 0) FROM item WHERE folder_id = ?")
                .bind(folder_id)
                .fetch_one(self.pool())
                .await?;
            if used.max(0) as u64 > limit {
                return Err(Error::QuotaExceeded(QuotaKind::PublicFolder));
            }
        }
        self.check_item_size(&l, class, size).await
    }

    /// A later save of an existing message is held to `MaxItemSize` too, with its new size; the quota is not tested
    /// again.
    pub(crate) async fn check_public_item_size(&self, folder_id: i64, class: &str, size: u64) -> Result<()> {
        self.check_item_size(&self.pf_limits(folder_id).await?, class, size).await
    }

    /// The folder's `MaxItemSize`, lowered to what the public folder mailbox takes. A folder without own value is not
    /// checked.
    async fn check_item_size(&self, l: &PfLimits, class: &str, size: u64) -> Result<()> {
        if calendar_class(class) {
            return Ok(());
        }
        let Some(own) = bytes_of(l.max_item_kb) else { return Ok(()) };
        let max = own.min(self.pf_mailbox_max_message_size().await?);
        if item_too_large(size, max) {
            return Err(Error::QuotaExceeded(QuotaKind::PublicFolderItemSize));
        }
        Ok(())
    }

    /// `MaxMessageSize` of the public folder mailbox: the larger of its send and receive limits, each the mailbox's own
    /// or else the organization's, and never more than the store's 1 GB.
    async fn pf_mailbox_max_message_size(&self) -> Result<u64> {
        const STORE_MAX: u64 = 1 << 30;
        let Some(id) = self.public_account_id().await? else { return Ok(STORE_MAX) };
        let attrs = self.attrs(id).await?;
        let org: Option<serde_json::Value> = match self.dir_meta("transport_config").await? {
            Some(json) => Some(serde_json::from_str(&json)?),
            None => None,
        };
        let limit = |attr: &str, key: &str| -> u64 {
            let own = attrs.iter().find(|a| a.name == attr).and_then(|a| a.value.parse::<u64>().ok());
            let org = match &org {
                Some(v) => v.get(key).and_then(serde_json::Value::as_u64),
                None => Some(crate::DEFAULT_ORG_MESSAGE_SIZE),
            };
            own.or(org).unwrap_or(STORE_MAX).min(STORE_MAX)
        };
        let send = limit("limits.max_send_size", "max_send_size");
        let receive = limit("limits.max_receive_size", "max_receive_size");
        Ok(send.max(receive))
    }

    /// The dumpster items of `account_id` (the public folders) past the retention of the folder they were deleted from.
    pub(crate) async fn expired_public_dumpster(&self, account_id: i64, now: i64, purges: i64) -> Result<Vec<(i64, i64)>> {
        // A negative value is "not set": such items follow the database retention (`Store::purge_expired`).
        Ok(sqlx::query_as(
            "SELECT d.item_id, d.deleted_at FROM item_dumpster d JOIN item i ON i.id = d.item_id \
             JOIN public_folder_limit p ON p.folder_id = d.orig_folder_id AND p.tag = ?3 \
             WHERE d.account_id = ?1 AND i.folder_id <> ?2 AND p.value >= 0 AND d.deleted_at <= ?4 - p.value",
        )
        .bind(account_id)
        .bind(purges)
        .bind(i64::from(RETENTION))
        .bind(now)
        .fetch_all(self.pool())
        .await?)
    }

    /// Public folder items past their folder's age limit go to Recoverable Items; returns how many.
    pub(crate) async fn expire_public_items(&self, now: chrono::DateTime<chrono::Utc>) -> Result<u64> {
        let folders: Vec<(i64, i64, i32)> = sqlx::query_as(
            "SELECT f.id, f.account_id, p.value FROM public_folder_limit p JOIN folder f ON f.id = p.folder_id \
             WHERE p.tag = ? AND p.value > 0",
        )
        .bind(i64::from(AGE_LIMIT))
        .fetch_all(self.pool())
        .await?;
        let mut moved = 0;
        for (folder, account, secs) in folders {
            let Some(before) = now.checked_sub_signed(chrono::Duration::seconds(i64::from(secs))) else {
                continue;
            };
            let items: Vec<(i64, chrono::DateTime<chrono::Utc>)> =
                sqlx::query_as("SELECT id, received_at FROM item WHERE folder_id = ? AND (flags & 64) = 0")
                    .bind(folder)
                    .fetch_all(self.pool())
                    .await?;
            for (id, received) in items {
                if received < before {
                    match self.delete_item(account, id).await {
                        Ok(()) => moved += 1,
                        // Removed meanwhile, or Recoverable Items is full: the next run tries again.
                        Err(Error::NotFound | Error::QuotaExceeded(_)) => {}
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::item_too_large;

    #[test]
    fn a_small_excess_is_accepted() {
        let kb = 1024;
        assert!(!item_too_large(100 * kb + 1_048_576, 100 * kb));
        assert!(item_too_large(100 * kb + 1_048_577, 100 * kb));
        let max = 100_000 * kb;
        assert!(!item_too_large(max + max / 10 - 1, max));
        assert!(item_too_large(max + max / 10, max));
    }
}
