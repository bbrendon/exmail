//! Recoverable Items (the "dumpster"), the retention purge, the quota report bookkeeping and the per-user read
//! state of public folders.
//!
//! The store keeps deleted messages for `RetainDeletedItemsFor` (`DeletedItemRetention`, 14 days) in
//! Recoverable Items\Deletions (`Folder.DeleteMessages`, `Mailbox.GetDeletedMessageSize`); the Managed Folder
//! Assistant expires them. Per-user read state in public folders: `Folder.UpdatePerUserReadUnreadTrackingEnabled`.

use crate::events;
use crate::store::{add_tombstone, next_modseq, orphan_candidates, soft_delete_tx, take_uid};
use crate::calendar_log::Trigger;
use crate::{Error, Folder, Item, Result, Store};
use chrono::Utc;
use std::collections::HashSet;

/// The folders of the Recoverable Items tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpsterFolder {
    /// `Recoverable Items` itself (EWS `recoverableitemsroot`).
    Root,
    /// `Deletions`: soft-deleted items (`recoverableitemsdeletions`).
    Deletions,
    /// `Purges`: items purged while a hold or Single Item Recovery applies (`recoverableitemspurges`).
    Purges,
    /// `Versions`: copy-on-write versions (`recoverableitemsversions`).
    Versions,
}

impl DumpsterFolder {
    pub fn special(self) -> &'static str {
        match self {
            Self::Root => "recoverableitems",
            Self::Deletions => "rdeletions",
            Self::Purges => "rpurges",
            Self::Versions => "rversions",
        }
    }
    pub const ALL: [DumpsterFolder; 4] =
        [Self::Root, Self::Deletions, Self::Purges, Self::Versions];
}

/// An item in the Recoverable Items tree.
#[derive(Debug, Clone)]
pub struct DumpsterItem {
    pub item: Item,
    /// The folder the item was deleted from (if it still exists).
    pub original_folder: Option<i64>,
    /// `PidTagDeletedOn`.
    pub deleted_at: chrono::DateTime<Utc>,
}

/// The holds of a mailbox that keep what a delete would destroy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hold {
    pub litigation: bool,
    pub single_item_recovery: bool,
}

impl Hold {
    /// `COWSession.HoldEnabled`.
    pub fn any(self) -> bool {
        self.litigation || self.single_item_recovery
    }
}

/// What a purge run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PurgeStats {
    pub mailboxes: u64,
    pub purged: u64,
    /// Expired items a litigation hold kept: moved to Purges instead of deleted.
    pub moved_to_purges: u64,
}

impl Store {
    pub(crate) async fn special_folder_opt(
        &self,
        account_id: i64,
        key: &str,
    ) -> Result<Option<Folder>> {
        Ok(sqlx::query_as(
            "SELECT id, account_id, parent_id, display_name, folder_class, role, uid_validity, uid_next, modseq, deleted, hidden, special \
             FROM folder WHERE account_id = ? AND special = ? AND deleted = 0",
        )
        .bind(account_id)
        .bind(key)
        .fetch_optional(self.pool())
        .await?)
    }

    /// The holds on a mailbox. An archive mailbox is under those of its primary as well.
    pub async fn hold(&self, account_id: i64) -> Result<Hold> {
        let primary: Option<i64> = sqlx::query_scalar("SELECT primary_id FROM archive_link WHERE archive_id = ?")
            .bind(account_id)
            .fetch_optional(self.pool())
            .await?;
        let mut hold = Hold::default();
        for id in std::iter::once(account_id).chain(primary) {
            let q = self.mailbox_quotas(id).await?;
            hold.litigation |= q.litigation_hold;
            hold.single_item_recovery |= q.single_item_recovery;
        }
        Ok(hold)
    }

    /// The hard delete of a held mailbox: the item moves to Recoverable Items\Purges. From a user folder it counts
    /// against the Recoverable Items quota like any delete (`DumpsterShutoff`: over it the delete fails, nothing is lost).
    pub(crate) async fn keep_in_purges(&self, item: &Item) -> Result<()> {
        let account_id = item.account_id;
        let Some(purges) = self.special_folder_opt(account_id, "rpurges").await? else {
            return Err(Error::Held);
        };
        if item.folder_id == purges.id {
            return Err(Error::Held);
        }
        let dumped = self.is_dumpster_folder(item.folder_id).await?;
        if !dumped {
            let limit = self.effective_quotas(account_id).await?.recoverable_items;
            if let Some(max) = limit.0
                && self.usage(account_id).await?.deleted_size + item.size.max(0) as u64 > max
            {
                return Err(Error::QuotaExceeded(crate::QuotaKind::RecoverableItems));
            }
        }
        let plan = if dumped { None } else { self.calendar_log_plan(item, Trigger::HardDelete, None).await? };
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        if let Some(plan) = &plan {
            Self::calendar_log_before_tx(&mut tx, item, plan, modseq).await?;
        }
        // `PidTagDeletedOn` and the folder it was deleted from stay what the first delete recorded.
        let first: Option<(Option<i64>, i64)> = sqlx::query_as("SELECT orig_folder_id, deleted_at FROM item_dumpster WHERE item_id = ?")
            .bind(item.id)
            .fetch_optional(&mut *tx)
            .await?;
        soft_delete_tx(&mut tx, item, purges.id, modseq).await?;
        crate::events::item_event(&mut tx, crate::events::MOVED, item.id, Some((item.id, item.created_modseq, item.folder_id))).await?;
        if let Some((folder, deleted_at)) = first.filter(|_| dumped) {
            sqlx::query("UPDATE item_dumpster SET orig_folder_id = ?, deleted_at = ? WHERE item_id = ?")
                .bind(folder)
                .bind(deleted_at)
                .bind(item.id)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(plan) = &plan {
            Self::calendar_log_after_tx(&mut tx, item, plan, modseq).await?;
        }
        tx.commit().await?;
        self.notify(account_id, Some(item.folder_id), modseq);
        Ok(())
    }

    /// A message that was sent without a copy: a held mailbox keeps it in Recoverable Items\\Purges, as Exchange does when
    /// the submitted message is removed (lab: EWS SendOnly). Without a hold nothing is stored.
    pub async fn keep_sent_without_copy(&self, account_id: i64, raw: &[u8]) -> Result<Option<Item>> {
        let Some(purges) = self.held_purges(account_id).await? else { return Ok(None) };
        let item = self.append_message(account_id, purges, raw, crate::Flags::SEEN, &[], None).await?;
        self.record_unsaved(item).await
    }

    /// The events of a message submitted from a draft that was then removed, so that nothing of it is stored: the
    /// draft is created, changed and deleted in Drafts.
    pub async fn log_unsaved_send(&self, account_id: i64) -> Result<()> {
        let drafts = self.folder_by_role(account_id, crate::FolderRole::Drafts).await?.id;
        let mut tx = self.begin_write().await?;
        let modseq = crate::store::next_modseq(&mut tx, account_id).await?;
        for kind in [events::CREATED, events::MODIFIED, events::DELETED] {
            // An id no stored item has; with the new modseq it makes an id string of its own.
            sqlx::query(
                "INSERT INTO event_history (account_id, at_ms, kind, is_folder, object_id, created_modseq, parent_id, ipm) \
                 VALUES (?, ?, ?, 0, (SELECT COALESCE(MAX(id), 0) + 1 FROM item), ?, ?, 1)",
            )
            .bind(account_id)
            .bind(Utc::now().timestamp_millis())
            .bind(kind)
            .bind(modseq)
            .bind(drafts)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.notify(account_id, Some(drafts), modseq);
        Ok(())
    }

    /// [`Store::keep_sent_without_copy`] for a message that has its own class and properties (a meeting message).
    pub async fn keep_typed_without_copy(&self, account_id: i64, message: crate::NewMessage) -> Result<Option<Item>> {
        let Some(purges) = self.held_purges(account_id).await? else { return Ok(None) };
        let item = self.create_message(account_id, purges, message).await?;
        self.record_unsaved(item).await
    }

    /// The Purges folder of a held mailbox, `None` without a hold.
    async fn held_purges(&self, account_id: i64) -> Result<Option<i64>> {
        if !self.hold(account_id).await?.any() {
            return Ok(None);
        }
        let purges = self.special_folder_opt(account_id, "rpurges").await?.ok_or(Error::Held)?;
        Ok(Some(purges.id))
    }

    async fn record_unsaved(&self, item: Item) -> Result<Option<Item>> {
        sqlx::query("INSERT OR REPLACE INTO item_dumpster (item_id, account_id, orig_folder_id, deleted_at) VALUES (?, ?, NULL, ?)")
            .bind(item.id)
            .bind(item.account_id)
            .bind(Utc::now().timestamp())
            .execute(self.writer())
            .await?;
        Ok(Some(item))
    }

    pub(crate) async fn is_dumpster_folder(&self, folder_id: i64) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM dumpster_folder WHERE id = ?)")
                .bind(folder_id)
                .fetch_one(self.pool())
                .await?,
        )
    }

    /// A folder of the Recoverable Items tree.
    pub async fn dumpster_folder(&self, account_id: i64, which: DumpsterFolder) -> Result<Folder> {
        self.special_folder_opt(account_id, which.special())
            .await?
            .ok_or(Error::NotFound)
    }

    /// The items in one folder of the tree, oldest deletion first.
    pub async fn dumpster_items(
        &self,
        account_id: i64,
        which: DumpsterFolder,
    ) -> Result<Vec<DumpsterItem>> {
        let folder = self.dumpster_folder(account_id, which).await?;
        let items = self.items(account_id, folder.id).await?;
        let rows: Vec<(i64, Option<i64>, i64)> = sqlx::query_as(
            "SELECT item_id, orig_folder_id, deleted_at FROM item_dumpster WHERE account_id = ?",
        )
        .bind(account_id)
        .fetch_all(self.pool())
        .await?;
        let mut out: Vec<DumpsterItem> = items
            .into_iter()
            .map(|item| {
                let r = rows.iter().find(|r| r.0 == item.id);
                DumpsterItem {
                    original_folder: r.and_then(|r| r.1),
                    deleted_at: r
                        .and_then(|r| chrono::DateTime::from_timestamp(r.2, 0))
                        .unwrap_or(item.received_at),
                    item,
                }
            })
            .collect();
        out.sort_by_key(|d| d.deleted_at);
        Ok(out)
    }

    /// Puts a recoverable item back: into `dest`, or its original folder (the Inbox if that is gone).
    pub async fn recover_item(
        &self,
        account_id: i64,
        item_id: i64,
        dest: Option<i64>,
    ) -> Result<Item> {
        let item = self.item(account_id, item_id).await?;
        if !self.is_dumpster_folder(item.folder_id).await? {
            return Err(Error::Invalid(
                "the item is not in Recoverable Items".into(),
            ));
        }
        let orig: Option<i64> =
            sqlx::query_scalar("SELECT orig_folder_id FROM item_dumpster WHERE item_id = ?")
                .bind(item_id)
                .fetch_optional(self.pool())
                .await?
                .flatten();
        let target = match dest.or(orig) {
            Some(f) if self.folder(account_id, f).await.is_ok() => f,
            _ => {
                self.folder_by_role(account_id, crate::FolderRole::Inbox)
                    .await?
                    .id
            }
        };
        let mut tx = self.begin_write().await?;
        let modseq = next_modseq(&mut tx, account_id).await?;
        let uid = take_uid(&mut tx, target).await?;
        add_tombstone(&mut tx, &item, modseq).await?;
        sqlx::query("UPDATE item SET folder_id = ?1, uid = ?2, modseq = ?3, created_modseq = ?3 WHERE id = ?4")
            .bind(target)
            .bind(uid)
            .bind(modseq)
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM item_dumpster WHERE item_id = ?")
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        crate::events::item_event(&mut tx, crate::events::MOVED, item_id, Some((item_id, item.created_modseq, item.folder_id))).await?;
        tx.commit().await?;
        self.emit(account_id, Some(item.folder_id), modseq);
        self.emit(account_id, Some(target), modseq);
        self.item(account_id, item_id).await
    }

    /// Destroys every item of Recoverable Items older than the retention of its mailbox (`now` is passed in so
    /// tests can move time). The Managed Folder Assistant's dumpster expiration with
    /// `RetainDeletedItemsFor` / the database's `DeletedItemRetention`.
    pub async fn purge_expired(&self, now: chrono::DateTime<Utc>) -> Result<PurgeStats> {
        let mut stats = PurgeStats::default();
        let accounts: Vec<i64> =
            sqlx::query_scalar("SELECT DISTINCT account_id FROM item_dumpster")
                .fetch_all(self.pool())
                .await?;
        for account_id in accounts {
            let retention = match self.deleted_item_retention(account_id).await {
                Ok(r) => r,
                Err(Error::NotFound) => continue,
                Err(e) => return Err(e),
            };
            let cutoff = now.timestamp() - retention.as_secs().min(i64::MAX as u64 / 2) as i64;
            // Under an absolute litigation hold (`MailboxData.AbsoluteLitigationHoldEnabled`)
            // an expired item is not deleted, `TagExpirationExecutor.AddToDoomedMoveToPurgesList` moves it to Recoverable Items\Purges, and
            // the enforcer then leaves Purges alone (`CollectItemsToExpire` processes only Deletions).
            let hold = self.hold(account_id).await?.litigation;
            let purges = if hold {
                self.special_folder_opt(account_id, "rpurges")
                    .await?
                    .map(|f| f.id)
            } else {
                None
            };
            if hold && purges.is_none() {
                continue;
            }
            // A public folder's own RetentionAgeLimit decides
            // how long the items deleted from it stay; the others follow the database.
            let mut ids: Vec<(i64, i64)> = sqlx::query_as(
                "SELECT d.item_id, d.deleted_at FROM item_dumpster d JOIN item i ON i.id = d.item_id JOIN account a ON a.id = d.account_id \
                 WHERE d.account_id = ?1 AND d.deleted_at <= ?2 AND i.folder_id <> ?3 AND NOT (a.kind = 'public' AND EXISTS \
                 (SELECT 1 FROM public_folder_limit p WHERE p.folder_id = d.orig_folder_id AND p.tag = ?4 AND p.value >= 0))",
            )
            .bind(account_id)
            .bind(cutoff)
            .bind(purges.unwrap_or(-1))
            .bind(i64::from(crate::pflimits::RETENTION))
            .fetch_all(self.pool())
            .await?;
            ids.extend(self.expired_public_dumpster(account_id, now.timestamp(), purges.unwrap_or(-1)).await?);
            if ids.is_empty() {
                continue;
            }
            stats.mailboxes += 1;
            let mut tx = self.begin_write().await?;
            let modseq = next_modseq(&mut tx, account_id).await?;
            for (id, deleted_at) in ids {
                let Some(item): Option<Item> = sqlx::query_as(concat!(
                    "SELECT ",
                    item_columns!(),
                    " FROM item WHERE account_id = ? AND id = ?"
                ))
                .bind(account_id)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                else {
                    continue;
                };
                if let Some(purges) = purges {
                    soft_delete_tx(&mut tx, &item, purges, modseq).await?;
                    // PidTagDeletedOn stays the original deletion time.
                    sqlx::query("UPDATE item_dumpster SET deleted_at = ? WHERE item_id = ?")
                        .bind(deleted_at)
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                    stats.moved_to_purges += 1;
                    continue;
                }
                add_tombstone(&mut tx, &item, modseq).await?;
                orphan_candidates(&mut tx, "id", id).await?;
                sqlx::query("DELETE FROM item WHERE id = ?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                stats.purged += 1;
            }
            tx.commit().await?;
        }
        self.expire_public_items(now).await?;
        // Calendar Logging has its own age limit (`CalendarLogExpirationEnforcer`, 31 days).
        stats.purged += self.purge_expired_calendar_logs(now).await?;
        Ok(stats)
    }

    /// Runs [`Store::purge_expired`] in the background until the store is closed: once shortly after the start
    /// and then every 15 minutes. (Exchange runs the expiration from its daily work cycle; a shorter period only
    /// makes items disappear closer to their expiry.)
    pub fn spawn_background(&self) {
        let store = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            loop {
                if store.pool().is_closed() {
                    return;
                }
                if let Err(e) = store.purge_disconnected(Utc::now()).await {
                    tracing::warn!(error = %e, "purge of disconnected mailboxes failed");
                }
                if let Err(e) = store.prune_events(Utc::now()).await {
                    tracing::warn!(error = %e, "removing old events failed");
                }
                match store.purge_expired(Utc::now()).await {
                    Ok(s) if s.purged > 0 => tracing::info!(
                        purged = s.purged,
                        mailboxes = s.mailboxes,
                        "purged expired Recoverable Items"
                    ),
                    Ok(_) => {}
                    Err(e) => tracing::warn!(error = %e, "Recoverable Items purge failed"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(900)).await;
            }
        });
    }

    // ------------------------------------------------------------------ quota report bookkeeping

    /// Whether the mailbox is due a quota message, and which. At most one per 24 hours less a minute
    /// (`MapiMailboxShape.QuotaWarningCheckInterval`), for the highest limit exceeded; records the time when it
    /// answers yes.
    pub async fn quota_report_due(
        &self,
        account_id: i64,
    ) -> Result<Option<crate::QuotaMessageClass>> {
        let status = self.storage_limit_status(account_id).await?;
        let Some(class) = crate::quota::report_for(status) else {
            return Ok(None);
        };
        let last = self
            .get_config(account_id, "quota.last_report")
            .await?
            .and_then(|v| v.get("at").and_then(|a| a.as_i64()));
        let now = Utc::now().timestamp();
        if last.is_some_and(|l| now - l < 86_400 - 60) {
            return Ok(None);
        }
        self.set_config(
            account_id,
            "quota.last_report",
            Some(&serde_json::json!({ "at": now, "class": class.header() })),
        )
        .await?;
        Ok(Some(class))
    }

    // ------------------------------------------------------------------ public folder read state

    /// Account, folder and flags of an item.
    async fn item_place(&self, item_id: i64) -> Result<Option<(i64, i64, i64)>> {
        Ok(sqlx::query_as("SELECT account_id, folder_id, flags FROM item WHERE id = ?")
            .bind(item_id)
            .fetch_optional(self.pool())
            .await?)
    }

    /// The items of a public folder the user has read.
    pub async fn public_read_items(&self, user_id: i64, folder_id: i64) -> Result<HashSet<i64>> {
        if self.pf_limits(folder_id).await?.per_user_read_disabled {
            let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM item WHERE folder_id = ? AND (flags & 1) <> 0")
                .bind(folder_id)
                .fetch_all(self.pool())
                .await?;
            return Ok(ids.into_iter().collect());
        }
        let ids: Vec<i64> = sqlx::query_scalar("SELECT r.item_id FROM item_read r JOIN item i ON i.id = r.item_id WHERE r.account_id = ? AND i.folder_id = ?")
            .bind(user_id)
            .bind(folder_id)
            .fetch_all(self.pool())
            .await?;
        Ok(ids.into_iter().collect())
    }

    /// Whether the user has read one public folder item.
    pub async fn public_item_read(&self, user_id: i64, item_id: i64) -> Result<bool> {
        if let Some((_, folder, flags)) = self.item_place(item_id).await?
            && self.pf_limits(folder).await?.per_user_read_disabled
        {
            return Ok(flags & 1 != 0);
        }
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM item_read WHERE account_id = ? AND item_id = ?)",
        )
        .bind(user_id)
        .bind(item_id)
        .fetch_one(self.pool())
        .await?)
    }

    /// Marks a public folder item read or unread for one user. The item itself (and other users' state) is
    /// untouched, and the change does not touch the item's change number: it is not a content change.
    pub async fn set_public_read(&self, user_id: i64, item_id: i64, read: bool) -> Result<()> {
        let Some((account, folder, flags)) = self.item_place(item_id).await? else {
            return Err(Error::NotFound);
        };
        // With PerUserReadStateEnabled off the folder has one
        // read state, the message's own.
        if self.pf_limits(folder).await?.per_user_read_disabled {
            let new = if read { flags | 1 } else { flags & !1 };
            if new != flags {
                self.set_flags(account, item_id, crate::Flags(new), None).await?;
            }
            return Ok(());
        }
        if read {
            sqlx::query(
                "INSERT OR IGNORE INTO item_read (item_id, account_id, read_at) VALUES (?, ?, ?)",
            )
            .bind(item_id)
            .bind(user_id)
            .bind(Utc::now().timestamp())
            .execute(self.writer())
            .await?;
        } else {
            sqlx::query("DELETE FROM item_read WHERE item_id = ? AND account_id = ?")
                .bind(item_id)
                .bind(user_id)
                .execute(self.writer())
                .await?;
        }
        Ok(())
    }

    /// Item and unread counts of a public folder as one user sees them (`PidTagContentCount`,
    /// `PidTagContentUnreadCount`), plus the total size.
    pub async fn public_folder_counts(
        &self,
        user_id: i64,
        folder_id: i64,
    ) -> Result<crate::FolderCounts> {
        let shared = self.pf_limits(folder_id).await?.per_user_read_disabled;
        let (total, unread, size): (i64, i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN ?3 THEN (flags & 1) = 0 ELSE NOT EXISTS(SELECT 1 FROM item_read r WHERE r.item_id = item.id AND r.account_id = ?1) END), 0), \
             COALESCE(SUM(size), 0) FROM item WHERE folder_id = ?2 AND (flags & 64) = 0",
        )
        .bind(user_id)
        .bind(folder_id)
        .bind(shared)
        .fetch_one(self.pool())
        .await?;
        Ok(crate::FolderCounts {
            total,
            unread,
            size,
        })
    }

    /// The items of a public folder with the user's read state.
    pub async fn public_items_for_user(
        &self,
        user_id: i64,
        folder_id: i64,
    ) -> Result<Vec<(Item, bool)>> {
        let read = self.public_read_items(user_id, folder_id).await?;
        let public = self.folder_account_id(folder_id).await?;
        Ok(self
            .items(public, folder_id)
            .await?
            .into_iter()
            .map(|i| {
                let r = read.contains(&i.id);
                (i, r)
            })
            .collect())
    }
}

impl Store {
    /// Logon-time quota check: when the mailbox is over a limit and no report went out in the last day, delivers
    /// the quota message straight into the Inbox (it bypasses the receive quota, as Exchange's report delivery
    /// does). Returns the class that was sent.
    pub async fn send_quota_report(
        &self,
        account_id: i64,
    ) -> Result<Option<crate::QuotaMessageClass>> {
        let Some(class) = self.quota_report_due(account_id).await? else {
            return Ok(None);
        };
        let account = self.account(account_id).await?;
        let domain = account
            .primary_address
            .rsplit_once('@')
            .map_or("localhost", |(_, d)| d)
            .to_owned();
        let q = self.effective_quotas(account_id).await?;
        let max = match class {
            crate::QuotaMessageClass::Warning => q.issue_warning,
            crate::QuotaMessageClass::Send => q.prohibit_send,
            crate::QuotaMessageClass::SendReceive => q.prohibit_send_receive,
        };
        let current = self.usage(account_id).await?.size;
        let date = Utc::now().to_rfc2822();
        let mid = format!("{}@{domain}", uuid::Uuid::new_v4());
        let raw = crate::quota_message(
            class,
            &account.primary_address,
            &format!("postmaster@{domain}"),
            current,
            max,
            &date,
            &mid,
        );
        let inbox = self
            .folder_by_role(account_id, crate::FolderRole::Inbox)
            .await?;
        self.append_delivered(account_id, inbox.id, raw.as_bytes(), crate::Flags::default())
            .await?;
        Ok(Some(class))
    }
}
