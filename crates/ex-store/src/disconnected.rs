//! Removed and disabled mailboxes (analysis/124).
//!
//! `account` is a view of the connected mailboxes; this module is the one place that reads the disconnected ones.
//! A mailbox that disconnects moves to a new internal id, so that whatever holds the old one (live sessions, device
//! and web session databases, queued work) finds no mailbox.
//!
//! Disconnecting and purging a large mailbox take seconds, so neither holds the write lock that long: a first short
//! transaction takes the mailbox out of use, [`Store::finish_disconnected`] then moves or removes its items in
//! batches, and a last one ends it. A run that stops in between is finished by the background task.
//!
//! The store sets the mailbox `Disabled` with a date (`Mailbox.Disable`), and hard deletes it once
//! `DeletedOn + MailboxRetention` has passed (`MapiDisp.MailboxCleanup.SynchronizeDirectoryAndMailboxTable`).

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::store::{NEXT_ACCOUNT_ID, retire_account_id};
use crate::{Error, Result, Source, Store};

/// How a mailbox is disconnected: what becomes of its user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disconnect {
    /// `Disable-Mailbox`: the user stays. Its password, group memberships and permissions elsewhere come back with
    /// the mailbox.
    Disable,
    /// `Remove-Mailbox`: the user is deleted, with all of that.
    Remove,
    /// The directory sync no longer finds the AD user. Everything the user had (settings, addresses, groups,
    /// permissions, app passwords) is set aside: in Exchange it is on the AD object, which comes back with it.
    Missing,
}

impl Disconnect {
    fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disabled",
            Self::Remove => "removed",
            Self::Missing => "missing",
        }
    }
}

/// A disconnected mailbox, as `Get-MailboxStatistics` lists it. Its `DisconnectReason` is `Disabled` however it was
/// disconnected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisconnectedMailbox {
    /// Internal id; names the mailbox to the functions of this module only.
    pub id: i64,
    /// The mailbox GUID it had.
    pub guid: Uuid,
    pub display_name: String,
    /// The primary address it had; another mailbox may have it by now. An archive's: its owner's.
    pub address: String,
    /// `user`, `shared`, `room`, `equipment` or `archive`.
    pub kind: String,
    /// The user it had is gone (removed, or `missing`).
    pub removed: bool,
    /// The sync disconnected it because the AD user was not found; `ad_guid` and `ad_dn` are that user's.
    pub missing: bool,
    pub ad_guid: Option<String>,
    pub ad_dn: Option<String>,
    pub disconnected_at: DateTime<Utc>,
    pub items: i64,
    pub size: i64,
    /// It was on litigation hold when it was disconnected.
    pub held: bool,
}

/// The tables keyed by the mailbox they belong to: their rows follow it to its new id. A test checks that every
/// table with an `account_id` column or a reference to `account_all` is here or in [`DROPPED_OR_SPECIAL`].
const MOVED: &[&str] = &[
    "folder",
    "item",
    "account_config",
    "account_attr",
    "mailbox_perm",
    "booking_policy",
    "booking_acl",
    "named_prop",
    "account_usage",
    "item_dumpster",
    "item_read",
    "event_history",
    "search_folder",
    "rule",
    "receive_folder",
    // Exchange keeps them with the mailbox until it is purged (`MailboxCleanup`: `DeliveredTo.RemoveAllEntriesForMailbox`).
    "delivered_to",
    "per_user_foreign",
    "mailbox_activity",
];

/// The tables of [`MOVED`] that can hold as many rows as a mailbox has items, with the column that picks a batch of
/// them. They move in batches.
const BATCHED: &[(&str, &str)] = &[("item_dumpster", "item_id"), ("item_read", "item_id"), ("event_history", "seq"), ("item", "id")];

/// Rows of one table that one write transaction moves or removes: well under a second.
const BATCH: i64 = 2000;

/// The `disconnect_reason` of the row whose rows are still moving away, and of a mailbox being destroyed. Neither
/// is listed.
const MOVING: &str = "moving";
const PURGING: &str = "purging";

/// A mailbox that is disconnected and whole.
const LISTED: &str = "disconnected_at IS NOT NULL AND disconnect_reason IN ('disabled', 'removed', 'missing') AND disconnect_from IS NULL";

/// Tables that [`Store::disconnect_mailbox`] treats by themselves.
#[cfg(test)]
const DROPPED_OR_SPECIAL: &[&str] = &["account_address", "app_password", "archive_link", "disconnected_ref"];

/// What the user of a mailbox holds elsewhere: the table, the condition that finds the rows of account `?1`, and the
/// rows as JSON.
const HELD: &[(&str, &str, &str)] = &[
    ("dir_group_member", "member_kind = 'account' AND member_id = ?1", "json_object('group_id', group_id, 'source', source)"),
    ("dir_group_sender", "trustee_kind = 'account' AND trustee_id = ?1", "json_object('group_id', group_id, 'list', list)"),
    ("group_perm", "trustee_kind = 'account' AND trustee_id = ?1", "json_object('group_id', group_id, 'rights', rights)"),
    (
        "mailbox_perm",
        "trustee_kind = 'account' AND trustee_id = ?1",
        "json_object('account_id', account_id, 'rights', rights, 'automap', automap, 'deny', deny)",
    ),
    ("folder_perm", "trustee_kind = 'account' AND trustee_id = ?1", "json_object('folder_id', folder_id, 'rights', rights)"),
    ("booking_acl", "trustee_kind = 'account' AND trustee_id = ?1", "json_object('account_id', account_id, 'list', list)"),
    (
        "account_attr",
        "name = 'forwarding_address' AND value = 'account:' || ?1",
        "json_object('account_id', account_id, 'source', source)",
    ),
];

/// What only a [`Disconnect::Missing`] sets aside besides [`HELD`]: the user's own settings, further addresses and
/// app passwords.
const HELD_MISSING: &[(&str, &str, &str)] = &[
    (
        "account_attr",
        "account_id = ?1 AND name NOT LIKE 'owa.%' AND name NOT IN ('retention.mrm_last_run', 'ad_missing')",
        "json_object('name', name, 'value', value, 'source', source)",
    ),
    ("account_address", "account_id = ?1", "json_object('address', address)"),
    (
        "app_password",
        "account_id = ?1",
        "json_object('label', label, 'hash', hash, 'nt_hashes', hex(nt_hashes), 'protocols', protocols, 'created', created, \
         'last_used', last_used, 'last_ip', last_ip, 'revoked', revoked)",
    ),
];

/// Puts a held row back for account `?1` (`?2`: the JSON), if what it belongs to is still there.
fn restore_sql(tbl: &str) -> Option<&'static str> {
    Some(match tbl {
        "dir_group_member" => {
            "INSERT OR IGNORE INTO dir_group_member (group_id, member_kind, member_id, source) \
             SELECT ?2 ->> 'group_id', 'account', ?1, ?2 ->> 'source' WHERE EXISTS(SELECT 1 FROM dir_group WHERE id = ?2 ->> 'group_id')"
        }
        "dir_group_sender" => {
            "INSERT OR IGNORE INTO dir_group_sender (group_id, list, trustee_kind, trustee_id) \
             SELECT ?2 ->> 'group_id', ?2 ->> 'list', 'account', ?1 WHERE EXISTS(SELECT 1 FROM dir_group WHERE id = ?2 ->> 'group_id')"
        }
        "group_perm" => {
            "INSERT OR IGNORE INTO group_perm (group_id, trustee_kind, trustee_id, rights) \
             SELECT ?2 ->> 'group_id', 'account', ?1, ?2 ->> 'rights' WHERE EXISTS(SELECT 1 FROM dir_group WHERE id = ?2 ->> 'group_id')"
        }
        "mailbox_perm" => {
            "INSERT OR IGNORE INTO mailbox_perm (account_id, trustee_kind, trustee_id, rights, automap, deny) \
             SELECT ?2 ->> 'account_id', 'account', ?1, ?2 ->> 'rights', ?2 ->> 'automap', ?2 ->> 'deny' \
             WHERE EXISTS(SELECT 1 FROM account_all WHERE id = ?2 ->> 'account_id')"
        }
        "folder_perm" => {
            "INSERT OR IGNORE INTO folder_perm (folder_id, trustee_kind, trustee_id, rights) \
             SELECT ?2 ->> 'folder_id', 'account', ?1, ?2 ->> 'rights' WHERE EXISTS(SELECT 1 FROM folder WHERE id = ?2 ->> 'folder_id')"
        }
        "booking_acl" => {
            "INSERT OR IGNORE INTO booking_acl (account_id, list, trustee_kind, trustee_id) \
             SELECT ?2 ->> 'account_id', ?2 ->> 'list', 'account', ?1 WHERE EXISTS(SELECT 1 FROM account_all WHERE id = ?2 ->> 'account_id')"
        }
        "account_attr" => {
            "INSERT OR IGNORE INTO account_attr (account_id, name, value, source) \
             SELECT coalesce(?2 ->> 'account_id', ?1), coalesce(?2 ->> 'name', 'forwarding_address'), coalesce(?2 ->> 'value', 'account:' || ?1), \
             ?2 ->> 'source' WHERE EXISTS(SELECT 1 FROM account_all WHERE id = coalesce(?2 ->> 'account_id', ?1))"
        }
        "app_password" => {
            "INSERT INTO app_password (account_id, label, hash, nt_hashes, protocols, created, last_used, last_ip, revoked) \
             VALUES (?1, ?2 ->> 'label', ?2 ->> 'hash', unhex(?2 ->> 'nt_hashes'), ?2 ->> 'protocols', ?2 ->> 'created', \
             ?2 ->> 'last_used', ?2 ->> 'last_ip', ?2 ->> 'revoked')"
        }
        _ => return None,
    })
}

type Row = (i64, Option<String>, String, String, String, String, i64, i64, i64, bool, Option<String>, Option<String>);

const SELECT: &str = "SELECT a.id, a.disconnected_guid, a.display_name, a.disconnected_address, a.kind, a.disconnect_reason, \
     a.disconnected_at, coalesce(u.items, 0), coalesce(u.size, 0), a.disconnected_held, a.disconnected_ad_guid, a.disconnected_ad_dn \
     FROM account_all a LEFT JOIN account_usage u ON u.account_id = a.id";

/// `kind`, old address, `disconnect_reason`, AD GUID, AD DN and password source of the row to reconnect.
type Reconnected = (String, String, String, Option<String>, Option<String>, Option<String>);

fn mailbox(r: Row) -> DisconnectedMailbox {
    DisconnectedMailbox {
        id: r.0,
        guid: r.1.as_deref().and_then(|g| Uuid::parse_str(g).ok()).unwrap_or_default(),
        display_name: r.2,
        address: r.3,
        kind: r.4,
        removed: r.5 != Disconnect::Disable.as_str(),
        missing: r.5 == Disconnect::Missing.as_str(),
        ad_guid: r.10,
        ad_dn: r.11,
        disconnected_at: DateTime::from_timestamp(r.6, 0).unwrap_or_default(),
        items: r.7,
        size: r.8,
        held: r.9,
    }
}

impl Store {
    /// Disconnects a mailbox, its archive with it: nothing finds, opens or delivers to it any more, its addresses
    /// and its AD link are free, and its content is kept until [`Store::purge_disconnected`]. Returns the id the
    /// disconnected mailbox now has.
    ///
    /// The hold checks of `Disable-Mailbox` and `Remove-Mailbox` are the caller's: the store, as Exchange's, has none.
    pub async fn disconnect_mailbox(&self, id: i64, how: Disconnect) -> Result<i64> {
        let kind: String = sqlx::query_scalar("SELECT kind FROM account WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool())
            .await?
            .ok_or(Error::NotFound)?;
        if kind == "public" || kind == "archive" {
            return Err(Error::Invalid(format!("the {kind} mailbox cannot be disconnected by itself")));
        }
        self.disconnect(id, how).await
    }

    /// Disconnects the archive mailbox `archive_id` alone (`Disable-Mailbox -Archive`, or another archive taking its
    /// place). Its owner is remembered, so that `Enable-Mailbox -Archive` brings it back while it is kept.
    pub(crate) async fn disconnect_archive(&self, archive_id: i64) -> Result<i64> {
        self.disconnect(archive_id, Disconnect::Disable).await
    }

    async fn disconnect(&self, id: i64, how: Disconnect) -> Result<i64> {
        let new = self.start_disconnect(id, how).await?;
        self.finish_disconnected().await?;
        Ok(new)
    }

    /// The first step of a disconnect: in one short transaction the mailbox (its archive with it) stops being one,
    /// its row under a new id is made, and everything but the [`BATCHED`] rows moves there.
    async fn start_disconnect(&self, id: i64, how: Disconnect) -> Result<i64> {
        // An archive is held when its owner is.
        let owner = self.archive_owner(id).await?.map(|l| l.primary_id);
        let held = self.hold(owner.unwrap_or(id)).await?.litigation;
        let archive = self.archive_link(id).await?.map(|l| l.archive_id);
        let mut tx = self.begin_write().await?;
        // The rows that refer to the mailbox move to its new id one table at a time.
        sqlx::query("PRAGMA defer_foreign_keys = ON").execute(&mut *tx).await?;
        let address: Option<String> = sqlx::query_scalar("SELECT primary_address FROM account WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let address = address.ok_or(Error::NotFound)?;
        let mut waiting = None;
        if let Some(archive) = archive {
            let active: bool = sqlx::query_scalar("SELECT active FROM archive_link WHERE archive_id = ?")
                .bind(archive)
                .fetch_one(&mut *tx)
                .await?;
            waiting = Some((disconnect_one(&mut tx, archive, how, held).await?, active));
        }
        let new = disconnect_one(&mut tx, id, how, held).await?;
        // Whose the disconnected archives are, which a removed user
        // takes with him.
        if how == Disconnect::Remove {
            sqlx::query("UPDATE account_all SET disconnected_with = NULL WHERE disconnected_with = ?").bind(new).execute(&mut *tx).await?;
        } else if let Some((archive, active)) = waiting {
            sqlx::query("UPDATE account_all SET disconnected_with = ?, disconnected_active = ? WHERE id = ?")
                .bind(new)
                .bind((how == Disconnect::Missing).then_some(active))
                .bind(archive)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(owner) = owner {
            sqlx::query("UPDATE account_all SET disconnected_with = ? WHERE id = ?").bind(owner).bind(new).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        self.dir_touched().await;
        if held {
            // Allowed with -IgnoreLegalHold only; nothing looks at the hold from here on.
            tracing::warn!(
                mailbox = %address,
                "a mailbox on litigation hold was disconnected: it is purged when MailboxRetention has passed"
            );
        }
        Ok(new)
    }

    /// Finishes the disconnects and purges that are under way (this process's own, or one that stopped halfway).
    /// Every step can run again.
    pub async fn finish_disconnected(&self) -> Result<()> {
        let moving: Vec<(i64, i64)> = sqlx::query_as("SELECT disconnect_from, id FROM account_all WHERE disconnect_from IS NOT NULL")
            .fetch_all(self.pool())
            .await?;
        for (old, new) in moving {
            while self.move_batch(old, new, BATCH).await? {}
            self.end_disconnect(old, new).await?;
        }
        let purging: Vec<i64> = sqlx::query_scalar("SELECT id FROM account_all WHERE disconnect_reason = ?")
            .bind(PURGING)
            .fetch_all(self.pool())
            .await?;
        for id in purging {
            while self.purge_batch(id, BATCH).await? {}
            let mut tx = self.begin_write().await?;
            retire_account_id(&mut tx, id).await?;
            sqlx::query("DELETE FROM account_all WHERE id = ? AND disconnect_reason = ?").bind(id).bind(PURGING).execute(&mut *tx).await?;
            tx.commit().await?;
        }
        Ok(())
    }

    /// Moves up to `limit` rows of each [`BATCHED`] table; `false` when a transaction found nothing to move.
    async fn move_batch(&self, old: i64, new: i64, limit: i64) -> Result<bool> {
        let mut tx = self.begin_write().await?;
        let mut moved = 0;
        for (tbl, key) in BATCHED {
            moved += sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE OR IGNORE {tbl} SET account_id = ?2 WHERE account_id = ?1 AND {key} IN \
                 (SELECT {key} FROM {tbl} WHERE account_id = ?1 LIMIT ?3)"
            )))
            .bind(old)
            .bind(new)
            .bind(limit)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        }
        tx.commit().await?;
        Ok(moved > 0)
    }

    /// The last step: what a session still wrote under the old id moves too, and the old row goes.
    async fn end_disconnect(&self, old: i64, new: i64) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("PRAGMA defer_foreign_keys = ON").execute(&mut *tx).await?;
        let there: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM account_all WHERE id = ? AND disconnect_from = ?)")
            .bind(new)
            .bind(old)
            .fetch_one(&mut *tx)
            .await?;
        if !there {
            return Ok(());
        }
        // The new row's usage is the empty one its insert made; the old one has counted every item.
        sqlx::query("DELETE FROM account_usage WHERE account_id = ?").bind(new).execute(&mut *tx).await?;
        for tbl in MOVED {
            sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE OR IGNORE {tbl} SET account_id = ?2 WHERE account_id = ?1")))
                .bind(old)
                .bind(new)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query(
            "UPDATE account_all SET disconnect_from = NULL, \
             modseq = max(modseq, coalesce((SELECT modseq FROM account_all WHERE id = ?1), 0)), \
             replica_next = max(replica_next, coalesce((SELECT replica_next FROM account_all WHERE id = ?1), 0)) WHERE id = ?2",
        )
        .bind(old)
        .bind(new)
        .execute(&mut *tx)
        .await?;
        retire_account_id(&mut tx, old).await?;
        sqlx::query("DELETE FROM account_all WHERE id = ?").bind(old).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Removes up to `limit` items of a mailbox being destroyed, leaving their files to the garbage collector;
    /// `false` when none is left.
    async fn purge_batch(&self, id: i64, limit: i64) -> Result<bool> {
        let mut tx = self.begin_write().await?;
        sqlx::query(
            "INSERT OR REPLACE INTO blob_orphan (hash, at) SELECT DISTINCT blob, ?1 FROM item WHERE id IN \
             (SELECT id FROM item WHERE account_id = ?2 LIMIT ?3) AND blob IS NOT NULL",
        )
        .bind(Utc::now().timestamp())
        .bind(id)
        .bind(limit)
        .execute(&mut *tx)
        .await?;
        let n = sqlx::query("DELETE FROM item WHERE id IN (SELECT id FROM item WHERE account_id = ?1 LIMIT ?2)")
            .bind(id)
            .bind(limit)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let events = sqlx::query("DELETE FROM event_history WHERE seq IN (SELECT seq FROM event_history WHERE account_id = ?1 LIMIT ?2)")
            .bind(id)
            .bind(limit)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(n > 0 || events > 0)
    }

    /// The disconnected mailboxes, oldest first.
    pub async fn disconnected_mailboxes(&self) -> Result<Vec<DisconnectedMailbox>> {
        let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!("{SELECT} WHERE {LISTED} ORDER BY a.disconnected_at, a.id")))
            .fetch_all(self.pool())
            .await?;
        Ok(rows.into_iter().map(mailbox).collect())
    }

    /// Connects a disconnected mailbox again, under `address` (its old one or another free one) and `display_name`,
    /// as a mailbox of `kind` (`None`: what it was). The id stays the one [`Store::disconnected_mailboxes`] gave.
    ///
    /// A disabled mailbox connected to its old address is connected to the user it had: the password, the link to
    /// the AD user, group memberships and permissions elsewhere come back with it. Any other address (and any removed
    /// mailbox) is another user, which has none of that.
    // The archive is connected by itself.
    pub async fn reconnect_mailbox(&self, id: i64, address: &str, display_name: &str, kind: Option<&str>) -> Result<()> {
        self.reconnect(id, address, display_name, kind, false).await
    }

    /// Connects a [`Disconnect::Missing`] mailbox to its AD user, who is there again, with everything the user had and
    /// the archive that went with it. `address` is the user's primary address now.
    pub async fn reconnect_returned(&self, id: i64, address: &str, display_name: &str) -> Result<()> {
        self.reconnect(id, address, display_name, None, true).await
    }

    async fn reconnect(&self, id: i64, address: &str, display_name: &str, kind: Option<&str>, returned: bool) -> Result<()> {
        let address = crate::directory::check_address(address)?;
        let mut tx = self.begin_write().await?;
        let row: Option<Reconnected> = sqlx::query_as(
            "SELECT kind, disconnected_address, disconnect_reason, disconnected_ad_guid, disconnected_ad_dn, disconnected_source \
             FROM account_all WHERE id = ? AND disconnected_at IS NOT NULL \
             AND disconnect_reason IN ('disabled', 'removed', 'missing') AND disconnect_from IS NULL",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let (was, old, reason, ad_guid, ad_dn, source) = row.ok_or(Error::NotFound)?;
        if was == "archive" {
            return Err(Error::Invalid("an archive mailbox is connected to a mailbox, not by itself".into()));
        }
        let kind = kind.unwrap_or(&was);
        if !["user", "shared", "room", "equipment"].contains(&kind) {
            return Err(Error::Invalid(format!("unknown mailbox kind {kind}")));
        }
        if returned && reason != Disconnect::Missing.as_str() {
            return Err(Error::NotFound);
        }
        let same_user = returned || (reason == Disconnect::Disable.as_str() && old.eq_ignore_ascii_case(&address));
        let used: bool = sqlx::query_scalar(crate::directory::ADDRESS_IN_USE).bind(&address).fetch_one(&mut *tx).await?;
        if used {
            return Err(Error::Conflict(address));
        }
        sqlx::query(
            "UPDATE account_all SET primary_address = ?, display_name = ?, kind = ?, disconnected_at = NULL, \
             disconnect_reason = NULL, disconnected_address = NULL, disconnected_guid = NULL, disconnected_ad_guid = NULL, \
             disconnected_ad_dn = NULL, disconnected_held = 0, disconnected_source = NULL WHERE id = ?",
        )
        .bind(&address)
        .bind(display_name)
        .bind(kind)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if !same_user {
            sqlx::query("UPDATE account_all SET password_hash = NULL, nt_hash = NULL WHERE id = ?").bind(id).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM disconnected_ref WHERE account_id = ?").bind(id).execute(&mut *tx).await?;
        } else if let Some(guid) = &ad_guid {
            // Unless the sync or an administrator has linked that AD user to another mailbox since.
            let linked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM account WHERE ad_guid = ?)")
                .bind(guid)
                .fetch_one(&mut *tx)
                .await?;
            if !linked {
                sqlx::query("UPDATE account_all SET source = ?, ad_guid = ?, ad_dn = ? WHERE id = ?")
                    .bind(source.as_deref().unwrap_or("ldap"))
                    .bind(guid)
                    .bind(&ad_dn)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query("DELETE FROM ad_no_mailbox WHERE ad_guid = ?").bind(guid).execute(&mut *tx).await?;
        }
        let held: Vec<(String, String)> = sqlx::query_as("SELECT tbl, data FROM disconnected_ref WHERE account_id = ?")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
        for (tbl, data) in held {
            if tbl == "account_address" {
                // A further address another recipient has taken meanwhile stays with that one.
                let a: String = sqlx::query_scalar("SELECT ? ->> 'address'").bind(&data).fetch_one(&mut *tx).await?;
                let used: bool = sqlx::query_scalar(crate::directory::ADDRESS_IN_USE).bind(&a).fetch_one(&mut *tx).await?;
                if !used {
                    sqlx::query("INSERT INTO account_address (account_id, address) VALUES (?, ?)").bind(id).bind(a).execute(&mut *tx).await?;
                }
            } else if let Some(sql) = restore_sql(&tbl) {
                sqlx::query(sql).bind(id).bind(data).execute(&mut *tx).await?;
            }
        }
        sqlx::query("DELETE FROM disconnected_ref WHERE account_id = ?").bind(id).execute(&mut *tx).await?;
        if returned {
            let archives: Vec<(i64, String, bool)> = sqlx::query_as(
                "SELECT id, disconnected_guid, disconnected_active FROM account_all WHERE disconnected_with = ? \
                 AND disconnect_reason = 'missing' AND disconnect_from IS NULL",
            )
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
            for (archive, guid, active) in archives {
                let guid = Uuid::parse_str(&guid).map_err(|_| Error::NotFound)?;
                connect_archive_row(&mut tx, archive, id, guid, active).await?;
            }
        } else {
            // Its archive is connected by itself now: the retention time counts from here, so that it is not destroyed
            // at once when the mailbox waited longer than that.
            sqlx::query("UPDATE account_all SET disconnected_at = ? WHERE disconnected_with = ? AND disconnect_reason = 'missing'")
                .bind(Utc::now().timestamp())
                .bind(id)
                .execute(&mut *tx)
                .await?;
            release_archives(&mut tx, id).await?;
        }
        // Another user's mailbox now: the archives the former one disabled are not this one's.
        if !same_user {
            sqlx::query("UPDATE account_all SET disconnected_with = NULL WHERE disconnected_with = ? AND disconnect_reason = 'disabled'")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        // This server derives the legacyExchangeDN from the primary address: the mail and reply addresses that name
        // the old one still reach the mailbox. Exchange keeps LegacyExchangeDN itself.
        if !old.eq_ignore_ascii_case(&address) {
            sqlx::query(
                "INSERT INTO account_attr (account_id, name, value, source) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (account_id, name) DO UPDATE SET value = value || char(10) || excluded.value",
            )
            .bind(id)
            .bind(crate::attrs::X500_ADDRESSES)
            .bind(ex_core::ids::legacy_dn(&old))
            .bind(Source::Local.as_str())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    /// Connects a disconnected archive mailbox to the mailbox `primary_id`, which has no archive (one it has disabled
    /// is disconnected first).
    pub async fn reconnect_archive(&self, id: i64, primary_id: i64) -> Result<()> {
        let guid = self
            .disconnected_mailboxes()
            .await?
            .into_iter()
            .find(|m| m.id == id && m.kind == "archive")
            .ok_or(Error::NotFound)?
            .guid;
        self.account(primary_id).await?;
        if let Some(l) = self.archive_link(primary_id).await? {
            if l.active {
                return Err(Error::Conflict("archive".into()));
            }
            self.disconnect_archive(l.archive_id).await?;
        }
        self.connect_archive(id, primary_id, guid).await
    }

    /// Destroys a disconnected mailbox now (`Remove-StoreMailbox`, `Remove-Mailbox -Permanent`). The message files
    /// are left to the garbage collector.
    pub async fn purge_disconnected_mailbox(&self, id: i64) -> Result<()> {
        self.start_purge(id, false).await?;
        self.finish_disconnected().await
    }

    /// The first step of a purge, one transaction: from here on [`Store::finish_disconnected`] destroys the mailbox,
    /// also after a stop. With `archives` the archive that waits for it is marked with it; else that one stays, as an
    /// ordinary disconnected mailbox.
    async fn start_purge(&self, id: i64, archives: bool) -> Result<()> {
        let mut tx = self.begin_write().await?;
        let n = sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE account_all SET disconnect_reason = ?1 WHERE id = ?2 AND {LISTED}")))
            .bind(PURGING)
            .bind(id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if n == 0 {
            return Err(Error::NotFound);
        }
        if archives {
            sqlx::query("UPDATE account_all SET disconnect_reason = ?1, disconnected_with = NULL WHERE disconnected_with = ?2 AND disconnect_reason = 'missing'")
                .bind(PURGING)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        } else {
            release_archives(&mut tx, id).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Destroys the disconnected mailboxes whose `MailboxRetention` (the database's current value) has passed, and
    /// logs each. No hold is looked at, as in Exchange; nothing else removes anything from a disconnected mailbox.
    ///
    /// Not the [`Disconnect::Missing`] ones: Exchange reads the AD object first and keeps a mailbox it cannot ask
    /// about, so the directory sync, which asks, destroys those ([`Store::purge_missing`]).
    pub async fn purge_disconnected(&self, now: DateTime<Utc>) -> Result<usize> {
        self.finish_disconnected().await?;
        self.disconnect_disabled_archives().await?;
        let mut purged = 0;
        for m in self.disconnected_mailboxes().await? {
            if !m.missing && self.purge_if_expired(&m, now).await? {
                purged += 1;
            }
        }
        Ok(purged)
    }

    /// Disconnects the archives that an older build only took away from their mailbox (`archive_link.active = 0`).
    /// Their retention time starts now.
    async fn disconnect_disabled_archives(&self) -> Result<()> {
        let disabled: Vec<i64> = sqlx::query_scalar("SELECT l.archive_id FROM archive_link l JOIN account a ON a.id = l.archive_id WHERE l.active = 0")
            .fetch_all(self.pool())
            .await?;
        for id in disabled {
            self.disconnect_archive(id).await?;
            tracing::info!("an archive disabled by an older version is now a disconnected mailbox: it is purged when MailboxRetention has passed");
        }
        // And one that was disconnected together with its missing user's mailbox: it is not coming back in use.
        sqlx::query(
            "UPDATE account_all SET disconnect_reason = 'disabled', disconnected_at = ?, disconnected_active = NULL \
             WHERE disconnect_reason = 'missing' AND disconnected_active = 0 AND disconnect_from IS NULL",
        )
        .bind(Utc::now().timestamp())
        .execute(self.writer())
        .await?;
        Ok(())
    }

    /// The archive `Enable-Mailbox -Archive` brings back to `primary_id`: the last one disabled, if it is still kept
    /// (and is `guid`, when one is asked for). Returns its id and GUID.
    // MailboxTaskHelper.IsArchiveRecoverable (the store still has that mailbox).
    pub(crate) async fn recoverable_archive(&self, primary_id: i64, guid: Option<Uuid>) -> Result<Option<(i64, Uuid)>> {
        self.finish_disconnected().await?;
        let last: Option<(i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT id, disconnected_guid FROM account_all WHERE kind = 'archive' AND disconnected_with = ? \
             AND disconnect_reason = 'disabled' AND {LISTED} ORDER BY disconnected_at DESC, id DESC LIMIT 1"
        )))
        .bind(primary_id)
        .fetch_optional(self.pool())
        .await?;
        Ok(last.and_then(|(id, g)| Some((id, Uuid::parse_str(&g).ok()?))).filter(|(_, g)| guid.is_none_or(|want| want == *g)))
    }

    /// Makes the disconnected archive `id` the archive of `primary_id`, which has none.
    pub(crate) async fn connect_archive(&self, id: i64, primary_id: i64, guid: Uuid) -> Result<()> {
        let mut tx = self.begin_write().await?;
        connect_archive_row(&mut tx, id, primary_id, guid, true).await?;
        tx.commit().await?;
        self.dir_touched().await;
        Ok(())
    }

    /// Destroys a [`Disconnect::Missing`] mailbox, its archive with it, if `MailboxRetention` has passed (with `dry`,
    /// only says whether it has). The caller has just asked AD and the user is not there.
    pub async fn purge_missing(&self, m: &DisconnectedMailbox, dry: bool) -> Result<bool> {
        let now = Utc::now();
        if dry || !self.expired(m, now).await? {
            return self.expired(m, now).await;
        }
        self.finish_disconnected().await?;
        self.start_purge(m.id, true).await?;
        self.finish_disconnected().await?;
        log_purge(m);
        Ok(true)
    }

    async fn expired(&self, m: &DisconnectedMailbox, now: DateTime<Utc>) -> Result<bool> {
        let retention = self.database_defaults().await?.mailbox_retention;
        Ok((now - m.disconnected_at).to_std().unwrap_or_default() >= retention)
    }

    async fn purge_if_expired(&self, m: &DisconnectedMailbox, now: DateTime<Utc>) -> Result<bool> {
        if !self.expired(m, now).await? {
            return Ok(false);
        }
        self.purge_disconnected_mailbox(m.id).await?;
        log_purge(m);
        Ok(true)
    }

    /// The objectGUIDs of the AD users whose mailbox was disabled or removed; the sync gives them no new one.
    pub async fn ad_without_mailbox(&self) -> Result<HashSet<String>> {
        let v: Vec<String> = sqlx::query_scalar("SELECT ad_guid FROM ad_no_mailbox").fetch_all(self.pool()).await?;
        Ok(v.into_iter().collect())
    }
}

fn log_purge(m: &DisconnectedMailbox) {
    tracing::info!(
        mailbox = %m.guid,
        name = %m.display_name,
        address = %m.address,
        disconnected = %m.disconnected_at,
        "purged a disconnected mailbox (and the archive kept with it): MailboxRetention has passed"
    );
    if m.held {
        tracing::warn!(mailbox = %m.guid, address = %m.address, "the purged mailbox was on litigation hold");
    }
}

/// Makes the disconnected archive row `id` the archive of `primary_id` again.
async fn connect_archive_row(tx: &mut sqlx::SqliteConnection, id: i64, primary_id: i64, guid: Uuid, active: bool) -> Result<()> {
    let n = sqlx::query(
        "UPDATE account_all SET primary_address = ?, disconnected_at = NULL, disconnect_reason = NULL, \
         disconnected_address = NULL, disconnected_guid = NULL, disconnected_held = 0, disconnected_source = NULL, \
         disconnected_with = NULL, disconnected_active = NULL WHERE id = ? AND disconnected_at IS NOT NULL",
    )
    .bind(ex_core::ids::archive_address(guid))
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(Error::NotFound);
    }
    sqlx::query("INSERT INTO archive_link (primary_id, archive_id, guid, active, created_at) VALUES (?, ?, ?, ?, ?)")
        .bind(primary_id)
        .bind(id)
        .bind(guid.to_string())
        .bind(active)
        .bind(Utc::now())
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// The mailbox `id` will not come back to its user (an administrator connects or destroys it): an archive that waited
/// for that is an ordinary disconnected mailbox, purged after its retention time.
async fn release_archives(tx: &mut sqlx::SqliteConnection, id: i64) -> Result<()> {
    sqlx::query("UPDATE account_all SET disconnect_reason = 'removed', disconnected_with = NULL WHERE disconnected_with = ? AND disconnect_reason = 'missing'")
        .bind(id)
        .execute(tx)
        .await?;
    Ok(())
}

async fn disconnect_one(tx: &mut sqlx::SqliteConnection, id: i64, how: Disconnect, held: bool) -> Result<i64> {
    let (address, ad_guid, ad_dn): (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT primary_address, ad_guid, ad_dn FROM account WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::NotFound)?;
    // An archive's GUID is the one of its link, which goes below.
    let linked: Option<String> = sqlx::query_scalar("SELECT guid FROM archive_link WHERE archive_id = ?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    // An archive's own address names nobody: it is listed under its owner's.
    let owner: Option<String> =
        sqlx::query_scalar("SELECT a.primary_address FROM archive_link l JOIN account_all a ON a.id = l.primary_id WHERE l.archive_id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let new: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT {NEXT_ACCOUNT_ID}"))).fetch_one(&mut *tx).await?;
    // The GUID names the mailbox among the disconnected ones; one address may have been disconnected before.
    let mut guid = linked.and_then(|g| Uuid::parse_str(&g).ok()).unwrap_or_else(|| ex_core::ids::mailbox_guid(&address));
    let taken: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM account_all WHERE disconnected_guid = ?)")
        .bind(guid.to_string())
        .fetch_one(&mut *tx)
        .await?;
    if taken {
        guid = Uuid::new_v4();
    }
    for &(tbl, cond, json) in HELD {
        if how != Disconnect::Remove {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO disconnected_ref (account_id, tbl, data) SELECT ?1, '{tbl}', {json} FROM {tbl} WHERE {cond}"
            )))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {tbl} WHERE {cond}"))).bind(id).execute(&mut *tx).await?;
    }
    if how == Disconnect::Missing {
        for &(tbl, cond, json) in HELD_MISSING {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "INSERT INTO disconnected_ref (account_id, tbl, data) SELECT ?1, '{tbl}', {json} FROM {tbl} WHERE {cond}"
            )))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
    }
    for sql in [
        "DELETE FROM account_address WHERE account_id = ?1",
        "DELETE FROM app_password WHERE account_id = ?1",
        // What Disable-Mailbox takes off the AD user (DisableMailbox_PropertiesToReset) is not there after a
        // reconnect. Outlook on the web's own settings and the assistant's mark are part of the mailbox.
        "DELETE FROM account_attr WHERE account_id = ?1 AND name NOT LIKE 'owa.%' AND name <> 'retention.mrm_last_run'",
        "DELETE FROM archive_link WHERE primary_id = ?1 OR archive_id = ?1",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *tx).await?;
    }
    let keep_password = how != Disconnect::Remove;
    // Its insert makes an empty `account_usage` row, which the last step replaces.
    sqlx::query(
        "INSERT INTO account_all (id, primary_address, display_name, password_hash, nt_hash, modseq, created_at, replica_next, \
         kind, hidden, source, ad_disabled, disconnected_at, disconnect_reason, disconnected_address, disconnected_guid, \
         disconnected_ad_guid, disconnected_ad_dn, disconnected_held, disconnect_from, disconnected_source) \
         SELECT ?2, 'disconnected:' || ?2, display_name, CASE WHEN ?9 THEN password_hash END, CASE WHEN ?9 THEN nt_hash END, \
         modseq, created_at, replica_next, kind, hidden, 'local', 0, ?3, ?4, ?5, ?6, ?7, ?8, ?10, ?1, source FROM account_all WHERE id = ?1",
    )
    .bind(id)
    .bind(new)
    .bind(Utc::now().timestamp())
    .bind(how.as_str())
    .bind(owner.as_ref().unwrap_or(&address))
    .bind(guid.to_string())
    .bind(&ad_guid)
    .bind(&ad_dn)
    .bind(keep_password)
    .bind(held)
    .execute(&mut *tx)
    .await?;
    for tbl in MOVED {
        if *tbl == "account_usage" || BATCHED.iter().any(|b| b.0 == *tbl) {
            continue;
        }
        sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE {tbl} SET account_id = ?2 WHERE account_id = ?1")))
            .bind(id)
            .bind(new)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("UPDATE disconnected_ref SET account_id = ?2 WHERE account_id = ?1").bind(id).bind(new).execute(&mut *tx).await?;
    // What other disconnected mailboxes set aside may name this one, which is under its new id when they come back.
    sqlx::query(
        "UPDATE disconnected_ref SET data = json_set(data, '$.account_id', ?2) WHERE data ->> 'account_id' = ?1 AND account_id <> ?2",
    )
    .bind(id)
    .bind(new)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE disconnected_ref SET data = json_set(data, '$.value', 'account:' || ?2) WHERE data ->> 'value' = 'account:' || ?1")
        .bind(id)
        .bind(new)
        .execute(&mut *tx)
        .await?;
    // Archives disconnected before follow their mailbox to its new id.
    sqlx::query("UPDATE account_all SET disconnected_with = ?2 WHERE disconnected_with = ?1").bind(id).bind(new).execute(&mut *tx).await?;
    sqlx::query(
        "UPDATE account_all SET primary_address = 'disconnected:' || id, disconnected_at = ?2, disconnect_reason = ?3, \
         source = 'local', ad_guid = NULL, ad_dn = NULL, ad_disabled = 0, password_hash = NULL, nt_hash = NULL WHERE id = ?1",
    )
    .bind(id)
    .bind(Utc::now().timestamp())
    .bind(MOVING)
    .execute(&mut *tx)
    .await?;
    // A missing user that is back gets this mailbox again, and one back too late a new one.
    if let Some(g) = &ad_guid
        && how != Disconnect::Missing
    {
        sqlx::query("INSERT OR IGNORE INTO ad_no_mailbox (ad_guid) VALUES (?)").bind(g).execute(&mut *tx).await?;
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two steps of the purge of a missing mailbox with a stop between them: nothing is left that no purge
    /// reaches, and the archive is never destroyed while the mailbox is kept.
    #[tokio::test]
    async fn a_stop_in_the_purge_of_a_missing_mailbox_is_finished_later() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).await.unwrap();
        let id = s.create_account("alice@contoso.com", "Alice", None).await.unwrap().id;
        s.enable_archive(id, None, "In-Place Archive - Alice").await.unwrap();
        s.disconnect_mailbox(id, Disconnect::Missing).await.unwrap();
        let later = Utc::now() + chrono::Duration::days(400);
        // The mailbox is kept: the store's purge takes neither it nor its archive, however old.
        assert_eq!(s.purge_disconnected(later).await.unwrap(), 0);
        let all = s.disconnected_mailboxes().await.unwrap();
        assert_eq!(all.len(), 2);
        let primary = all.iter().find(|m| m.kind != "archive").unwrap();
        // Stopped right after the first transaction.
        s.start_purge(primary.id, true).await.unwrap();
        s.purge_disconnected(Utc::now()).await.unwrap();
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM account_all WHERE disconnected_at IS NOT NULL").fetch_one(s.pool()).await.unwrap();
        assert_eq!(rows, 0);
    }

    /// What an older build left (`archive_link.active = 0`, or a disabled archive set aside with its missing
    /// mailbox) becomes a disconnected archive, dated now, with its content.
    #[tokio::test]
    async fn an_archive_disabled_by_an_older_build_is_disconnected_from_now() {
        for missing in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let s = Store::open(dir.path()).await.unwrap();
            let id = s.create_account("alice@contoso.com", "Alice", None).await.unwrap().id;
            let link = s.enable_archive(id, None, "A").await.unwrap();
            let inbox = s.folder_by_role(link.archive_id, crate::FolderRole::Inbox).await.unwrap().id;
            s.append_message(link.archive_id, inbox, b"Subject: a\r\n\r\nx\r\n", Default::default(), &[], None).await.unwrap();
            sqlx::query("UPDATE archive_link SET active = 0, created_at = '2001-01-01T00:00:00Z'").execute(s.writer()).await.unwrap();
            if missing {
                s.disconnect_mailbox(id, Disconnect::Missing).await.unwrap();
                sqlx::query("UPDATE account_all SET disconnected_at = 0 WHERE disconnected_at IS NOT NULL").execute(s.writer()).await.unwrap();
            }
            let began = Utc::now().timestamp();
            assert_eq!(s.purge_disconnected(Utc::now()).await.unwrap(), 0);
            let m = s.disconnected_mailboxes().await.unwrap().into_iter().find(|m| m.kind == "archive").expect("listed");
            assert!(!m.missing && m.disconnected_at.timestamp() >= began && m.items == 1, "{missing}: {m:?}");
            assert_eq!(m.guid, link.guid);
            // It is the one the mailbox gets back.
            let owner = if missing {
                let owner = s.disconnected_mailboxes().await.unwrap().into_iter().find(|m| m.kind != "archive").unwrap();
                s.reconnect_returned(owner.id, "alice@contoso.com", "Alice").await.unwrap();
                owner.id
            } else {
                id
            };
            assert!(s.archive_of(owner).await.unwrap().is_none());
            let back = s.enable_archive(owner, None, "A").await.unwrap();
            assert_eq!((back.guid, s.usage(back.archive_id).await.unwrap().items), (link.guid, 1));
        }
    }

    /// An archive that waited for a mailbox an administrator connects gets its own retention time from then on.
    #[tokio::test]
    async fn connecting_a_missing_mailbox_does_not_destroy_its_archive() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).await.unwrap();
        let id = s.create_account("alice@contoso.com", "Alice", None).await.unwrap().id;
        s.enable_archive(id, None, "In-Place Archive - Alice").await.unwrap();
        let gone = s.disconnect_mailbox(id, Disconnect::Missing).await.unwrap();
        sqlx::query("UPDATE account_all SET disconnected_at = 0 WHERE disconnected_at IS NOT NULL").execute(s.writer()).await.unwrap();
        s.reconnect_mailbox(gone, "alice@contoso.com", "Alice", None).await.unwrap();
        assert_eq!(s.purge_disconnected(Utc::now()).await.unwrap(), 0);
        assert_eq!(s.disconnected_mailboxes().await.unwrap().len(), 1);
    }

    /// A table added later must be named: otherwise a disconnected mailbox would leave its rows behind.
    #[tokio::test]
    async fn every_table_of_a_mailbox_is_accounted_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT m.name FROM sqlite_master m WHERE m.type = 'table' AND m.name <> 'account_all' AND \
             (EXISTS(SELECT 1 FROM pragma_table_info(m.name) WHERE name = 'account_id') \
              OR EXISTS(SELECT 1 FROM pragma_foreign_key_list(m.name) WHERE \"table\" = 'account_all'))",
        )
        .fetch_all(store.pool())
        .await
        .unwrap();
        for t in &tables {
            assert!(MOVED.contains(&t.as_str()) || DROPPED_OR_SPECIAL.contains(&t.as_str()), "{t} is not handled");
        }
        // The view shows every column of the table but its own.
        let missing: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM pragma_table_info('account_all') WHERE name NOT LIKE 'disconnect%' \
             AND name NOT IN (SELECT name FROM pragma_table_info('account'))",
        )
        .fetch_all(store.pool())
        .await
        .unwrap();
        assert_eq!(missing, Vec::<String>::new());
        // A disconnect copies the row to its new id column by column: a new column goes into that list too.
        let columns: i64 = sqlx::query_scalar("SELECT count(*) FROM pragma_table_info('account_all')").fetch_one(store.pool()).await.unwrap();
        assert_eq!(columns, 25);
    }

    /// A server that stops in the middle of a disconnect or a purge: the mailbox is out of use from the first step,
    /// and the next run ends it.
    #[tokio::test]
    async fn a_disconnect_or_purge_stopped_halfway_is_finished() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let ann = store.create_account("ann@example.com", "Ann", None).await.unwrap().id;
        let inbox = store.folder_by_role(ann, crate::FolderRole::Inbox).await.unwrap().id;
        for i in 0..5 {
            let mime = format!("Subject: {i}\r\n\r\nbody {i}\r\n");
            store.append_message(ann, inbox, mime.as_bytes(), crate::Flags::default(), &[], None).await.unwrap();
        }
        let new = store.start_disconnect(ann, Disconnect::Disable).await.unwrap();
        assert!(store.move_batch(ann, new, 2).await.unwrap());
        store.close().await;

        let store = Store::open(dir.path()).await.unwrap();
        assert!(store.account(ann).await.is_err());
        assert!(store.account_by_address("ann@example.com").await.unwrap().is_none());
        assert!(store.disconnected_mailboxes().await.unwrap().is_empty());
        assert!(matches!(store.reconnect_mailbox(new, "ann@example.com", "Ann", None).await, Err(Error::NotFound)));
        store.finish_disconnected().await.unwrap();
        let m = store.disconnected_mailboxes().await.unwrap().remove(0);
        assert_eq!((m.id, m.items), (new, 5));
        store.reconnect_mailbox(new, "ann@example.com", "Ann", None).await.unwrap();
        assert_eq!(store.items(new, inbox).await.unwrap().len(), 5);
        assert_eq!(store.usage(new).await.unwrap().items, 5);

        let gone = store.disconnect_mailbox(new, Disconnect::Remove).await.unwrap();
        sqlx::query("UPDATE account_all SET disconnect_reason = ? WHERE id = ?").bind(PURGING).bind(gone).execute(store.writer()).await.unwrap();
        assert!(store.purge_batch(gone, 2).await.unwrap());
        store.close().await;

        let store = Store::open(dir.path()).await.unwrap();
        assert!(store.disconnected_mailboxes().await.unwrap().is_empty());
        store.finish_disconnected().await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM account_all) + (SELECT count(*) FROM item)")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}
