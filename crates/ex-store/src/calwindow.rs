//! The calendar items of a folder that can intersect a time window (migration 0021).
//!
//! `item.cal_start`, `cal_end` and `cal_recurring` are generated from `props`, so they are right for every write path by
//! construction and there is no backfill to wait for. The call is a pre-filter: it returns a superset of what the caller's exact
//! test (`ex_cal::Occurrence::overlaps`, the series expansion) keeps, and the caller still applies that test.

use crate::{Item, Result, Store};
use chrono::{DateTime, Utc};

/// The statement behind [`Store::calendar_window`] (public for the plan test).
#[doc(hidden)]
pub const CALENDAR_WINDOW_SQL: &str = concat!(
    "SELECT ",
    item_columns!(),
    " FROM item WHERE account_id = ?1 AND folder_id = ?2 AND (flags & 64) = 0 AND id IN (",
    "SELECT id FROM item WHERE account_id = ?1 AND folder_id = ?2 AND cal_start IS NOT NULL AND cal_start <= ?4 AND cal_end >= ?3 ",
    "UNION SELECT id FROM item WHERE account_id = ?1 AND folder_id = ?2 AND cal_recurring = 1 ",
    "UNION SELECT id FROM item WHERE account_id = ?1 AND folder_id = ?2 AND cal_start IS NULL AND substr(item_class, 1, 15) = 'IPM.Appointment'",
    ") ORDER BY uid"
);

impl Store {
    /// The items of the folder (hidden ones excluded, ordered by uid like [`Store::items`]) that can show up in the window
    /// `[from, to)`: every recurring item (its occurrences are expanded by the caller), the single items whose time span meets
    /// the window, and the appointments whose start could not be read from their properties (the caller reports those).
    ///
    /// Bounds are widened by a second: the columns hold whole seconds, the exact comparison is the caller's.
    pub async fn calendar_window(
        &self,
        account_id: i64,
        folder_id: i64,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Item>> {
        let items: Vec<Item> = sqlx::query_as(CALENDAR_WINDOW_SQL)
            .bind(account_id)
            .bind(folder_id)
            .bind(from.timestamp().saturating_sub(1))
            .bind(to.timestamp().saturating_add(1))
            .fetch_all(self.pool())
            .await?;
        crate::store::count_rows(items.len());
        Ok(items)
    }
}
