//! Duplicate delivery detection: a message already delivered to a mailbox (same Message-ID, same Date) is not stored again.

use ex_rules::props::{PropTag, PropValue, Style};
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

/// The properties delivery gives a message: who received it (the mailbox it was delivered to, as an
/// `EX` participant, which a delivered message file does not name) and the read receipt it asks for.
pub(crate) async fn set_delivery_props(tx: &mut crate::writer::WriteTx, account_id: i64, item_id: i64, flags: Flags) -> Result<()> {
    let (address, name): (String, String) =
        sqlx::query_as("SELECT primary_address, display_name FROM account WHERE id = ?").bind(account_id).fetch_one(&mut **tx).await?;
    let name = if name.is_empty() { address.clone() } else { name };
    // Lab: the DN of these properties is upper case.
    let dn = ex_core::ids::legacy_dn(&address).to_ascii_uppercase();
    let entry_id = PropValue::Binary(ex_rules::ids::address_book_entry_id(&dn));
    let search_key = PropValue::Binary(format!("EX:{dn}\0").into_bytes());
    let text = |s: &str| PropValue::Unicode(s.to_owned());
    // (ReceivedBy id, ReceivedRepresenting id) of each member.
    let members = [
        ((0x003F, 0x0043), entry_id),
        ((0x0040, 0x0044), text(&name)),
        ((0x0051, 0x0052), search_key),
        ((0x0075, 0x0077), text("EX")),
        ((0x0076, 0x0078), text(&dn)),
        ((0x5D07, 0x5D08), text(&address)),
    ];
    for ((by, representing), value) in members {
        let mut w = ex_rules::wire::Writer::new();
        value.write(&mut w, Style::Nspi);
        let bytes = w.into_vec();
        for id in [by, representing] {
            sqlx::query("INSERT OR REPLACE INTO item_prop (item_id, tag, value) VALUES (?, ?, ?)")
                .bind(item_id)
                .bind(i64::from(PropTag::new(id, value.ptype()).0))
                .bind(&bytes)
                .execute(&mut **tx)
                .await?;
        }
    }
    // PidTagReadReceiptRequested and PidTagNonReceiptNotificationRequested (lab: both on a delivered message).
    if flags.contains(Flags::READ_RECEIPT_PENDING) {
        let mut w = ex_rules::wire::Writer::new();
        PropValue::Bool(true).write(&mut w, Style::Nspi);
        let bytes = w.into_vec();
        for id in [0x0029, 0x0C06] {
            sqlx::query("INSERT OR REPLACE INTO item_prop (item_id, tag, value) VALUES (?, ?, ?)")
                .bind(item_id)
                .bind(i64::from(PropTag::new(id, PropValue::Bool(true).ptype()).0))
                .bind(&bytes)
                .execute(&mut **tx)
                .await?;
        }
    }
    Ok(())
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

    #[tokio::test]
    async fn a_delivered_message_names_who_received_it_and_the_receipt_asked_for() {
        use crate::{Flags, FolderRole, Store};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let a = store.create_account("a@example.test", "A", None).await.unwrap();
        let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap().id;
        let raw = b"From: b@remote.test\r\nTo: a@example.test\r\nSubject: s\r\n\r\nx\r\n";
        let tags = async |flags: Flags| {
            let item = store.append_delivered(a.id, inbox, raw, flags).await.unwrap();
            store.item_overlay(a.id, item.id).await.unwrap().iter().map(|p| p.tag >> 16).collect::<Vec<_>>()
        };
        let plain = tags(Flags::default()).await;
        assert!([0x003F, 0x0040, 0x0043, 0x0044, 0x0051, 0x0052, 0x0075, 0x0076, 0x0077, 0x0078, 0x5D07, 0x5D08].iter().all(|id| plain.contains(id)), "{plain:x?}");
        assert!(!plain.contains(&0x0029));
        let asked = tags(Flags::READ_RECEIPT_PENDING).await;
        assert!(asked.contains(&0x0029) && asked.contains(&0x0C06), "{asked:x?}");
    }

    #[test]
    fn hash_depends_on_id_case_and_folder() {
        assert_eq!(hash("", 0), 0);
        assert_eq!(hash("a@x", 0), hash("a@x", 0));
        assert_ne!(hash("a@x", 0), hash("A@x", 0));
        assert_ne!(hash("a@x", 0), hash("a@x", 7));
    }
}
