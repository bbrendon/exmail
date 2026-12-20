//! Pinned messages (Outlook's "Pin": the message stays at the top of the list).
//!
//! A pinned message has `PidTagRenewTime` (0x0F01, `ItemSchema.RenewTime`) set to `Util.PinnedItemValue`, the
//! 1 September 4500 UTC (`PinMessageAction.BuildRuleAction`, `MailboxSession` pins the flagged messages with it). The
//! list orders by `PidTagDeliveryOrRenewTime` (0x0F02, `ItemSchema.ReceivedOrRenewTime`): the renew time when there is
//! one, else the delivery time, so a pinned message sorts first. Unpinning removes the property.

use chrono::{DateTime, TimeZone, Utc};

use crate::error::Result;
use crate::mapi::PropBlob;
use crate::model::Item;
use crate::store::Store;

/// `PidTagRenewTime` (PT_SYSTIME).
pub const RENEW_TIME: u32 = 0x0F01_0040;
/// 100 ns ticks between 1601-01-01 and the Unix epoch.
const FILETIME_UNIX_EPOCH: i64 = 116_444_736_000_000_000;

/// `Util.PinnedItemValue`.
pub fn pinned_value() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(4500, 9, 1, 0, 0, 0).single().expect("valid date")
}

pub fn pinned_filetime() -> u64 {
    (pinned_value().timestamp() * 10_000_000 + FILETIME_UNIX_EPOCH) as u64
}

/// The value of a stored `PidTagRenewTime`.
pub fn renew_time(overlay: &[PropBlob]) -> Option<DateTime<Utc>> {
    let b = overlay.iter().find(|b| b.tag == RENEW_TIME)?;
    let ticks = (u64::from_le_bytes(b.value.get(..8)?.try_into().ok()?) as i64).checked_sub(FILETIME_UNIX_EPOCH)?;
    DateTime::from_timestamp(ticks.div_euclid(10_000_000), (ticks.rem_euclid(10_000_000) * 100) as u32)
}

/// A renew time at or after `Util.PinnedItemValue` marks a pinned message.
pub fn is_pinned(overlay: &[PropBlob]) -> bool {
    renew_time(overlay).is_some_and(|t| t >= pinned_value())
}

impl Store {
    /// Pins or unpins a message (`ItemSchema.RenewTime` = `PinnedItemValue` / deleted).
    pub async fn set_pinned(&self, account_id: i64, item_id: i64, pinned: bool) -> Result<Item> {
        if pinned {
            let set = [PropBlob { tag: RENEW_TIME, value: pinned_filetime().to_le_bytes().to_vec() }];
            self.set_item_overlay(account_id, item_id, &set, &[]).await
        } else {
            let old = self.item_overlay(account_id, item_id).await?;
            if !old.iter().any(|b| b.tag == RENEW_TIME) {
                return self.item(account_id, item_id).await;
            }
            self.set_item_overlay(account_id, item_id, &[], &[0x0F01]).await
        }
    }

    /// Ids of the pinned messages in a folder (those with [`Flags::PINNED`]), newest delivery first.
    pub async fn pinned_item_ids(&self, account_id: i64, folder_id: i64) -> Result<Vec<i64>> {
        self.pinned_item_ids_class(account_id, folder_id, None).await
    }

    /// [`Store::pinned_item_ids`] restricted to Focused (`Some(false)`) or Other (`Some(true)`) messages.
    pub async fn pinned_item_ids_class(&self, account_id: i64, folder_id: i64, other: Option<bool>) -> Result<Vec<i64>> {
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM item WHERE account_id = ?1 AND folder_id = ?2 AND (flags & 32768) <> 0 AND (flags & 64) = 0 \
             AND (?3 IS NULL OR (COALESCE(json_extract(props, '$.InferenceClassification'), 0) = 1) = ?3) \
             ORDER BY received_at DESC, id DESC",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(other)
        .fetch_all(self.pool())
        .await?;
        Ok(ids)
    }

    /// A page of the listed items of a folder, newest delivery first, with the pinned ones first (Outlook's Pin; Exchange sorts by
    /// `ReceivedOrRenewTime`, and a pinned message has the far-future renew time). `offset` and `limit` count over the whole list,
    /// the pinned messages (few) first, then the others by delivery time without reading past them.
    pub async fn items_page_pinned_first(&self, account_id: i64, folder_id: i64, offset: i64, limit: i64) -> Result<Vec<Item>> {
        self.items_page_pinned_first_class(account_id, folder_id, None, offset, limit).await
    }

    /// [`Store::items_page_pinned_first`] for the Focused (`Some(false)`) or Other (`Some(true)`) messages only (Focused Inbox).
    pub async fn items_page_pinned_first_class(&self, account_id: i64, folder_id: i64, other: Option<bool>, offset: i64, limit: i64) -> Result<Vec<Item>> {
        let (offset, limit) = (offset.max(0), limit.max(0));
        let pinned = self.pinned_item_ids_class(account_id, folder_id, other).await?;
        let p = pinned.len() as i64;
        let mut ids: Vec<i64> = pinned.iter().skip(offset as usize).take(limit as usize).copied().collect();
        let rest = limit - ids.len() as i64;
        if rest > 0 {
            let regular: Vec<i64> = sqlx::query_scalar(
                "SELECT id FROM item WHERE account_id = ?1 AND folder_id = ?2 AND (flags & 64) = 0 AND (flags & 32768) = 0 \
                 AND (?3 IS NULL OR (COALESCE(json_extract(props, '$.InferenceClassification'), 0) = 1) = ?3) \
                 ORDER BY received_at DESC, id DESC LIMIT ?4 OFFSET ?5",
            )
            .bind(account_id)
            .bind(folder_id)
            .bind(other)
            .bind(rest)
            .bind((offset - p).max(0))
            .fetch_all(self.pool())
            .await?;
            ids.extend(regular);
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<Item> = sqlx::query_as(concat!(
            "SELECT ",
            item_columns!(),
            " FROM item WHERE +account_id = ? AND id IN (SELECT value FROM json_each(?))"
        ))
        .bind(account_id)
        .bind(serde_json::to_string(&ids)?)
        .fetch_all(self.pool())
        .await?;
        let mut by_id: std::collections::HashMap<i64, Item> = rows.into_iter().map(|i| (i.id, i)).collect();
        let items: Vec<Item> = ids.iter().filter_map(|id| by_id.remove(id)).collect();
        crate::store::count_rows(items.len());
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_value_round_trips() {
        let b = PropBlob { tag: RENEW_TIME, value: pinned_filetime().to_le_bytes().to_vec() };
        assert_eq!(renew_time(std::slice::from_ref(&b)), Some(pinned_value()));
        assert!(is_pinned(&[b]));
        assert!(!is_pinned(&[]));
    }
}
